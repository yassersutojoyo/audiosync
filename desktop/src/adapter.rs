//! The UI's [`Backend`] over the audio backend.
//!
//! The windows show what the audio backend lists, the sources to capture, the
//! connected outputs and the AirPlay speakers with their settings, and every
//! user action becomes audio backend calls, decided by the session rules of
//! `audiosync-core` (`policy::session`): switching a speaker on starts
//! streaming, switching the last one off stops it, an output that can't start
//! is turned off, a source that quits ends the session. AirPlay speakers count
//! like any other speaker; one that can't play from AudioSync (AirPlay 2
//! only) is listed with that note and stays off, with a notice when the user
//! tries it. One that asks for a password asks the user for it when they
//! switch it on (the snapshot's [`PasswordPrompt`]), never on auto-connect,
//! which posts a notice instead. An Apple TV that asks for a PIN is paired
//! when the user switches it on (never by auto-connect, which only posts a
//! notice): the
//! snapshot's [`PinPrompt`] asks the UI for the PIN, and once paired the
//! speaker is on and streaming starts like for any speaker switched on. What
//! happens on its own comes from
//! [`AudioBackend::poll`], which [`Backend::poll`] passes on, and the adapter
//! turns it into notices. Notices carry a [`NoticeMessage`]; the UI words it.
//!
//! The chosen source, groups, auto-connect marks and notices live here, not in
//! the audio backend. The double-audio notice (the source heard straight from
//! an output as well as through AudioSync) follows what the backend reports:
//! it is posted when the outputs it names change, changed in place when only
//! which of them AudioSync plays to changes, and cleared when the cause is
//! gone. Once dismissed, it stays away for the same source and those outputs
//! (or fewer of them) until that app quits.
//!
//! AirPlay discovery that runs but has found no speaker for 20 seconds is
//! no notice: the snapshot says so ([`AppState::airplay_none_found`]), and
//! the speaker list carries a note about the network and Windows Firewall.
//! It goes once a speaker is listed and comes back after another 20 seconds
//! without one; while discovery is dead, the AirPlay notice with its Retry
//! says so instead.
//!
//! The user's choices outlive a restart (`crate::settings`): the adapter
//! reads the settings file before the first listing and hands the saved
//! switches, volumes and delays to the audio backend, which keeps them by ID
//! for a device that isn't there yet; at each poll it writes the file again
//! if anything changed. Like the Mac app, a launch doesn't start streaming
//! by itself, except through an auto-connect speaker that is there. Saved
//! settings of a device that is gone stay in the file for when it is back;
//! one saved as on that no listing has shown since launch doesn't count as a
//! speaker that is on until it is listed. A device Windows lists under a new
//! endpoint ID (a USB device plugged into another USB port) takes over what
//! was set for its old ID, which is forgotten, when exactly one gone output
//! with something set has its name and kind.
//!
//! Speakers are named by the core's speaker keys: `lc:` and the endpoint ID
//! for a local output, `ap:` and the speaker's ID for an AirPlay speaker, so
//! groups and auto-connect marks hold both. A Google Cast speaker is `cc:`
//! and its device ID; it stays out of groups, since one plays at a time.
//! Sources are `system`, or `app:` with the app's process ID
//! and executable (`app:2000:spotify.exe`), so a process ID that Windows gives
//! to another app later is never taken for the chosen one.
//!
//! The debug log gets what the user asked for, what the session rules
//! decided, the notices posted and the source list whenever it changes; the
//! audio backend logs what it did itself.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use audiosync_airplay::discovery::shown_text;
use audiosync_core::channels::InputPair;
use audiosync_core::clock;
use audiosync_core::eq::{EqSettings, UserCurve, sanitized_curves};
use audiosync_core::policy::airplay_groups::has_row;
use audiosync_core::policy::airplay_pairing::{
    self as pairing_rules, Appeared, EveryTimeAction, EveryTimeListed, OffReason,
};
use audiosync_core::policy::airplay_reconnect::{
    NoticeClear, NoticeEnd, SenderNews, SenderNotice, notice_clear, ptp_notice_clears,
    ptp_notice_raised, sender_notices_cleared,
};
use audiosync_core::policy::airplay_standby::StandbyMarks;
use audiosync_core::policy::auto_connect;
use audiosync_core::policy::delay::{
    native_airplay_adjustment_ms, native_airplay_latency_ms, sanitize_airplay_adjustment_ms,
    sanitize_offset_ms,
};
use audiosync_core::policy::presets::{
    self, LeftOff, Preset, RecallAction, RecallMember, RecallOther, RecallStep,
};
use audiosync_core::policy::session::{
    AutoStartGate, DropReason, Incident, SpeakerEvent, StartOrigin, StreamingAction, reaction,
    source_switch, starts, streaming_after,
};
use audiosync_core::policy::source_quit::WhenSourceQuits;
use audiosync_core::policy::speakers::{NoticeSubject, Notices, SpeakerKey, compare_names};
use audiosync_core::policy::zones::{self, CastLeftOff, MemberKind, Situation, Step, Zone, Zones};
use audiosync_core::reader::DRIFT_TOLERANCE_MS;
use audiosync_core::volume::{NO_ZONE_POSITION, device_level, own_joining, row_level};
use icu_normalizer::DecomposingNormalizerBorrowed;

use crate::audio::backend::{
    AirPlayAvailability, AirPlayInfo, AirPlayProblem, AudioBackend, BackendError, BackendEvent,
    CastDiscovery, CastInfo, CastProblem, CastStatus, OutputInfo, OutputKind, ProductKind,
    SourceId, SourceInfo, StopReason, ZoneVolumes,
};
use crate::audio::backend::{AirPlayPinPrompt, PairingPhase};
use crate::audio::cast_address::{self, CastAddress};
use audiosync_core::calibrate_all::{
    AirPlayShared, Applied, Class, EndReason, RowState, Sheet, Take, Target, airplay_moves,
};

use crate::audio::calibrate_all::{self, AllRun, Finished, Member, Progress, ZoneScope};
use crate::audio::calibration::{self, CalibrationRun, Failure, MicrophoneId};
use crate::audio::capture::{WHOLE_SYSTEM_NAME, describe_pair};
use crate::audio::outputs::{MicKind, unnumbered};
use crate::audio::routing::{DirectPath, DirectReason};
use crate::audio::silent_output::{Platform as SilentPlatform, SilentInstall};
use crate::audio::system_master::{MasterNotice, RowFold};
use crate::data_folder;
use crate::debug_log::DebugLog;
use crate::settings::{
    self, KeptAside, MixMode, Retried, SavedCurve, SavedEqualizer, SavedGroup, SavedHidden,
    SavedInput, SavedMix, SavedMixApp, SavedPreset, SavedSource, SavedSpeaker, SavedZone, Settings,
    SettingsFile,
};
use crate::speaker_names::SpeakerNames;
use crate::ui_model::{
    self, AbsentMember, AllPhase, AllProgress, AppState, Availability, Backend, CalibrateAllState,
    CalibrationState, CastAddressCheck, CastAddressError, CastGroup, CastList, CastMembers,
    CastRow, CastState, HiddenSpeaker, InTarget, LeftOutRow, MasterSource, MixApp, Notice,
    NoticeMessage, PasswordPrompt, PinPhase, PinPrompt, PowerControl, PresetError, PresetLeftOff,
    SheetRow, SheetState, SilentOutput, Source, SourceKind, SourceName, Speaker, SpeakerKind,
    SwitchName, ViewSettings, Waiting, ZoneError, ZoneSheet,
};

/// The source list is read again every this many polls, about every three
/// seconds: it takes a snapshot of the running processes, and apps that play
/// audio come and go rarely.
const SOURCE_POLLS: u32 = 6;

/// A settings save that failed is tried again this many polls later, about
/// every thirty seconds: a Windows sign-out ends the app without the quit
/// save, so a change made just before must not wait for the next one.
const SAVE_RETRY_POLLS: u32 = 60;

/// How long the window waits for a settings save, which most disks finish
/// well within; one that takes longer goes on beside it.
const SAVE_WAIT: Duration = Duration::from_millis(50);

/// How long a quit waits, in all, for the settings to be on disk.
const QUIT_SAVE_WAIT: Duration = Duration::from_secs(10);

/// How long the tests wait for a save, which is as long as it takes.
const TESTS_WAIT: Duration = Duration::from_secs(3600);

/// A settings save the disk still works on, and where its answer comes.
struct Saving {
    settings: Settings,
    answer: Receiver<io::Result<Option<Retried>>>,
}

/// How long the master rests before its move is logged, so a drag or a
/// held volume key writes one line.
const MASTER_LOG_SETTLE: Duration = Duration::from_millis(500);

/// A master move not logged yet: where it began, where it is, what moved it
/// last and when.
struct MasterMove {
    from: f64,
    to: f64,
    by: MasterSource,
    at: Instant,
}

fn master_volume_line(from: f64, to: f64, by: MasterSource) -> String {
    format!(
        "master volume {:.0} -> {:.0} ({})",
        from.round(),
        to.round(),
        by.word()
    )
}

/// The results of the last Calibrate All, kept until closed or out of date.
struct KeptSheet {
    sheet: Sheet,
    /// The speakers its rows describe, as they were at the start.
    members: Vec<Member>,
    /// The microphone's rate the run recorded at.
    rate: u32,
    /// The input it recorded with; `None` when it recorded nothing.
    microphone: Option<MicrophoneId>,
    /// The microphone or the capture stopped the run.
    failure: Option<Failure>,
    /// The last Measure Again ended early, so the named speaker's row stayed.
    again_ended: Option<(String, EndReason)>,
    /// What Apply wrote, kept for Undo while every value still holds.
    applied: Option<Applied>,
    /// The AirPlay adjustment A before and after Apply. Undo and the check
    /// that drops it use A, not L, so a new L_s changes neither (S238).
    airplay_adjustment: Option<(f64, f64)>,
    undone: bool,
}

#[derive(Default)]
struct CalibrateAll {
    /// A run or a Measure Again, while it holds the outputs.
    run: Option<AllRun>,
    /// What the card shows while no run is under way.
    phase: AllPhase,
    sheet: Option<KeptSheet>,
    endings: u64,
    /// Outputs left out by kind that the user chose Include Anyway for,
    /// until the results close.
    included: BTreeSet<String>,
    /// The zone Calibrate Zone measures, until the results close or a
    /// whole run starts (spec S255).
    zone: Option<MeasuredZone>,
    /// The sheet is open, from the first click until Close
    /// (CalibrateAllStatus.shown).
    shown: bool,
}

/// The zone of a Calibrate Zone run as it was at the start.
struct MeasuredZone {
    id: String,
    /// Its member keys then: losing one ends the run (spec S240).
    members: Vec<String>,
}

/// After this many polls, 20 seconds, of AirPlay discovery without a single
/// AirPlay speaker found, the speaker list says so and what to check: a
/// Windows Firewall that blocks AudioSync, or a network Windows counts as
/// Public while AudioSync is allowed on Private ones only, keeps the
/// receivers' answers out, and the list would just stay empty.
const NONE_FOUND_POLLS: u32 = 40;

/// How long after a recall a member that fails to start goes into the
/// preset notice (spec S266): 30 s of polls, past an AirPlay connect's
/// retries.
const RECALL_WATCH_POLLS: u32 = 60;

/// The preset notice on screen: its preset and the speaker keys it names,
/// so it goes once they are all on (spec S265).
#[derive(Debug)]
struct PresetNoticeCause {
    id: String,
    keys: Vec<String>,
}

/// A recall's members that are starting: one that fails to start goes into
/// the preset notice as a line instead of a notice of its own (spec S266).
#[derive(Debug)]
struct RecallWatch {
    preset: String,
    keys: Vec<String>,
    polls_left: u32,
}

/// The UI's ID of the whole-system source.
const SYSTEM_KEY: &str = "system";

/// The source the next start captures.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Chosen {
    WholeSystem,
    /// An app, kept when it quits and followed by its executable when it
    /// starts again with a new process ID.
    App {
        root_pid: u32,
        executable: String,
        name: String,
    },
    /// An input device, kept while it is unplugged.
    Input {
        endpoint_id: String,
        name: String,
    },
    /// Several apps by executable: only these mixed, or every app except
    /// these. Always two or more with [`MixMode::Only`], one or more with
    /// [`MixMode::AllExcept`] ([`mix_choice`]).
    Mix {
        mode: MixMode,
        apps: Vec<SavedMixApp>,
    },
}

impl Chosen {
    fn from_source(source: &SourceInfo) -> Chosen {
        match source.id {
            SourceId::WholeSystem => Chosen::WholeSystem,
            SourceId::App { root_pid } => Chosen::App {
                root_pid,
                executable: source.executable.clone(),
                name: source.name.clone(),
            },
            SourceId::Input { ref endpoint_id } => Chosen::Input {
                endpoint_id: endpoint_id.clone(),
                name: source.name.clone(),
            },
            // The listing offers no mix; one is put together by checking apps.
            SourceId::Apps { .. } | SourceId::AppsExcept { .. } => Chosen::WholeSystem,
        }
    }

    fn id(&self) -> SourceId {
        match self {
            Chosen::WholeSystem => SourceId::WholeSystem,
            Chosen::App { root_pid, .. } => SourceId::App {
                root_pid: *root_pid,
            },
            Chosen::Input { endpoint_id, .. } => SourceId::Input {
                endpoint_id: endpoint_id.clone(),
            },
            // `chosen_source` finds the processes of an "only these" mix.
            Chosen::Mix {
                mode: MixMode::Only,
                apps,
            } => SourceId::Apps {
                root_pids: Vec::new(),
                executables: apps.iter().map(|app| app.executable.clone()).collect(),
            },
            Chosen::Mix {
                mode: MixMode::AllExcept,
                apps,
            } => SourceId::AppsExcept {
                executables: apps.iter().map(|app| app.executable.clone()).collect(),
            },
        }
    }

    /// The name the log and the notices use.
    fn shown_name(&self) -> String {
        match self {
            Chosen::WholeSystem => WHOLE_SYSTEM_NAME.to_owned(),
            Chosen::App { name, .. } | Chosen::Input { name, .. } => name.clone(),
            Chosen::Mix {
                mode: MixMode::Only,
                apps,
            } => mix_names(apps).join(", "),
            Chosen::Mix {
                mode: MixMode::AllExcept,
                apps,
            } => format!("All Apps Except {}", mix_names(apps).join(", ")),
        }
    }

    /// The name the notices about the chosen source use, `None` for the whole system.
    fn notice_name(&self) -> Option<SourceName> {
        match self {
            Chosen::WholeSystem => None,
            Chosen::Mix {
                mode: MixMode::Only,
                apps,
            } => Some(SourceName::Apps(mix_names(apps))),
            Chosen::Mix {
                mode: MixMode::AllExcept,
                apps,
            } => Some(SourceName::AllAppsExcept(mix_names(apps))),
            chosen => Some(SourceName::Named(chosen.shown_name())),
        }
    }

    /// The UI's ID of this source.
    fn key(&self) -> String {
        match self {
            Chosen::WholeSystem => SYSTEM_KEY.to_owned(),
            Chosen::App {
                root_pid,
                executable,
                ..
            } => app_key(*root_pid, executable),
            Chosen::Input { endpoint_id, .. } => input_key(endpoint_id),
            Chosen::Mix { mode, apps } => {
                let executables: Vec<&str> =
                    apps.iter().map(|app| app.executable.as_str()).collect();
                let tag = match mode {
                    MixMode::Only => "only",
                    MixMode::AllExcept => "except",
                };
                format!("mix:{tag}:{}", executables.join(","))
            }
        }
    }
}

/// A source as a failed switch's notice names it.
fn switch_name(chosen: &Chosen) -> SwitchName {
    chosen
        .notice_name()
        .map_or(SwitchName::System, SwitchName::Source)
}

/// A mix's apps by name, as the source menu lists them.
fn mix_names(apps: &[SavedMixApp]) -> Vec<String> {
    apps.iter()
        .map(|app| {
            if app.name.is_empty() {
                app.executable.clone()
            } else {
                app.name.clone()
            }
        })
        .collect()
}

/// The mode the several-apps list shows for `chosen`: a mix's own, "only
/// these" for one app, else `remembered`.
fn mix_mode(chosen: &Chosen, remembered: MixMode) -> MixMode {
    match chosen {
        Chosen::Mix { mode, .. } => *mode,
        Chosen::App { .. } => MixMode::Only,
        _ => remembered,
    }
}

/// Compares app names as the Mac's `localizedCaseInsensitiveCompare` orders
/// the several-apps list (S211): by letter ignoring case and accents, an
/// accent only breaking a tie, and digits not compared by value.
pub(crate) fn compare_app_names(a: &str, b: &str) -> Ordering {
    fn letters(name: &str) -> impl Iterator<Item = char> + '_ {
        DecomposingNormalizerBorrowed::new_nfd()
            .normalize_iter(name.chars())
            .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
            .flat_map(char::to_lowercase)
    }
    letters(a)
        .cmp(letters(b))
        .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
}

/// The apps the several-apps list shows checked under `mode`.
fn mix_checked(chosen: &Chosen, mode: MixMode) -> Vec<SavedMixApp> {
    match chosen {
        Chosen::Mix { mode: own, apps } if *own == mode => apps.clone(),
        Chosen::App {
            executable, name, ..
        } if mode == MixMode::Only => vec![SavedMixApp {
            executable: executable.clone(),
            name: name.clone(),
        }],
        _ => Vec::new(),
    }
}

/// The source for `apps` used as `mode` says: none left is the whole
/// system, one app in "only these" a plain app (found by its executable at
/// the next listing), otherwise a mix. Repeats are dropped, without case.
fn mix_choice(mode: MixMode, apps: Vec<SavedMixApp>) -> Chosen {
    let mut kept: Vec<SavedMixApp> = Vec::new();
    for app in apps {
        if !app.executable.is_empty()
            && !kept
                .iter()
                .any(|other| other.executable.eq_ignore_ascii_case(&app.executable))
        {
            kept.push(app);
        }
    }
    match (mode, kept.len()) {
        (_, 0) => Chosen::WholeSystem,
        (MixMode::Only, 1) => {
            let app = kept.remove(0);
            Chosen::App {
                root_pid: 0,
                name: if app.name.is_empty() {
                    app.executable.clone()
                } else {
                    app.name
                },
                executable: app.executable,
            }
        }
        _ => Chosen::Mix { mode, apps: kept },
    }
}

/// Checking or unchecking `app` in the several-apps list showing `mode`.
fn mix_toggle(chosen: &Chosen, mode: MixMode, app: SavedMixApp) -> Chosen {
    let mut apps = mix_checked(chosen, mode);
    let before = apps.len();
    apps.retain(|kept| !kept.executable.eq_ignore_ascii_case(&app.executable));
    if apps.len() == before {
        apps.push(app);
    }
    mix_choice(mode, apps)
}

/// Whether `a` and `b` capture the same app, or the same apps in "only these"
/// mode in any order, without case.
fn same_apps(a: &Chosen, b: &Chosen) -> bool {
    match (a, b) {
        (Chosen::App { executable: a, .. }, Chosen::App { executable: b, .. }) => {
            a.eq_ignore_ascii_case(b)
        }
        (
            Chosen::Mix {
                mode: MixMode::Only,
                apps: a,
            },
            Chosen::Mix {
                mode: MixMode::Only,
                apps: b,
            },
        ) => {
            a.len() == b.len()
                && a.iter().all(|app| {
                    b.iter()
                        .any(|other| other.executable.eq_ignore_ascii_case(&app.executable))
                })
        }
        _ => false,
    }
}

/// A notice as it was posted.
#[derive(Clone, Debug)]
struct Posted {
    id: u64,
    message: NoticeMessage,
    time: String,
}

/// What the double-audio notice is about: the source, by its UI ID, and the
/// outputs it names, by endpoint ID and name.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HeardTwiceSubject {
    source: String,
    endpoints: Vec<(String, String)>,
}

/// The source, and its channel pair, that played when the user picked
/// another one while streaming: what a failed switch goes back to (S141).
#[derive(Clone, Debug)]
struct SwitchedFrom {
    chosen: Chosen,
    pair: u16,
}

/// The UI's backend over an audio backend. See the module documentation.
pub struct AudioAdapter<A: AudioBackend> {
    audio: A,
    /// The sources as last listed, the whole system first.
    sources: Vec<SourceInfo>,
    chosen: Chosen,
    /// The mode the several-apps list shows while no mix is chosen.
    mix_mode: MixMode,
    /// The last mix that was in use, while another source is (S354).
    last_mix: Option<Chosen>,
    /// The executables of the chosen "only these" mix that the last listing
    /// showing any of them listed: the quit notice names them (S227).
    mix_ran_last: Vec<String>,
    /// The endpoint IDs of the last listing, to tell which outputs appeared.
    listed: BTreeSet<String>,
    /// The last name of every output listed, for a notice about one that is
    /// gone.
    names: BTreeMap<String, String>,
    /// The outputs whose name Windows didn't give when last listed.
    nameless: BTreeSet<String>,
    /// The last kind of every output listed, to tell a device listed under
    /// a new endpoint ID.
    kinds: BTreeMap<String, OutputKind>,
    /// The kind each local zone member was last listed as before this run,
    /// by speaker key, from the settings file.
    saved_kinds: BTreeMap<String, OutputKind>,
    /// The kind each network speaker last showed in this run, by speaker key
    /// (P244).
    products: BTreeMap<String, ProductKind>,
    /// The kind each network zone member showed before this run (P244).
    saved_products: BTreeMap<String, ProductKind>,
    /// The endpoint IDs a device left when what was set for it followed it
    /// to a new one ([`AudioAdapter::move_output`]), until they are listed
    /// again: the same device's old IDs, not other devices of its name.
    left_behind: BTreeSet<String>,
    /// The AirPlay speaker IDs of the last listing, to tell which appeared.
    airplay_listed: BTreeSet<String>,
    /// The AirPlay speakers the user switched on in this stream: one that
    /// asks for a code every time stays on while listed. The marks go when
    /// a stream that ran stops (S223).
    airplay_on_by_hand: BTreeSet<String>,
    /// The AirPlay speakers listed as open that refused a session for want
    /// of a pairing, went off asking for a PIN outside the user's attempt,
    /// or refused again right after pairing in it, and the pairs and groups
    /// a member refused for a password, and those whose prompt the user
    /// cancelled (S520): auto-connect leaves them off until the user turns
    /// one on, so a refusal never loops (S349).
    airplay_refused: BTreeMap<String, AirPlayProblem>,
    /// Set while a web remote command runs: the AirPlay speakers it switches
    /// on start no attempt, so they never pair or prompt (S257).
    from_phone: bool,
    /// Whether streaming ran at the last look, to tell when it stopped.
    streamed: bool,
    /// The last name of every AirPlay speaker listed.
    airplay_names: BTreeMap<String, String>,
    /// Polls in a row with AirPlay discovery running and no AirPlay speaker
    /// listed; from [`NONE_FOUND_POLLS`] on, the speaker list says none was
    /// found.
    airplay_quiet_polls: u32,
    /// The last name of every Google Cast speaker listed, by device ID.
    cast_names: BTreeMap<String, String>,
    /// Polls in a row with Cast discovery running and no Cast speaker
    /// listed, as for AirPlay.
    cast_quiet_polls: u32,
    /// Where the Cast speakers' offsets and formats are kept; `None` keeps
    /// them until AudioSync quits.
    cast_file: Option<PathBuf>,
    /// What that file holds as last written or read.
    cast_saved: Option<String>,
    /// The file was checked before its first save this run, and a copy of
    /// it kept aside if it didn't read ([`keep_unread_cast_file_aside`]).
    cast_file_checked: bool,
    /// The file was there at launch but couldn't be read, so the Cast
    /// memory started without it.
    cast_unread_at_launch: bool,
    /// The Cast speakers the user added by address, as the settings keep
    /// them (spec C18).
    cast_addresses: Vec<String>,
    /// The device ID a browse found at each of those addresses, kept for the
    /// next launch (spec C18).
    cast_found_ids: BTreeMap<String, String>,
    /// Whether something answers at an address the user adds.
    cast_probe: fn(&CastAddress) -> bool,
    /// The speaker keys marked auto-connect.
    auto_connect: BTreeSet<String>,
    /// A debug launch keeps auto-connect off until it quits, holds the
    /// speakers saved as on off and writes no settings
    /// ([`crate::debug_log::NO_AUTO_CONNECT_VAR`]).
    auto_connect_skipped: bool,
    /// The speakers hidden with Hide Speaker, in the order they were hidden.
    hidden: Vec<SavedHidden>,
    /// The channel pair each input device plays, by endpoint ID; 1-2 for
    /// one without an entry.
    input_pairs: BTreeMap<String, u16>,
    /// What the latest switch made while streaming switched away from.
    switched_from: Option<SwitchedFrom>,
    /// The names the user gave speakers (spec S228).
    custom_names: SpeakerNames,
    /// The groups as saved; only the Mac still shows them (S248).
    groups: Vec<SavedGroup>,
    /// The zones (spec S245), migrated from the groups once (S248).
    zones: Zones,
    /// The speaker presets (spec S251), the overlapping groups among them
    /// once (S254).
    presets: Vec<Preset>,
    /// The IDs of the presets saved before the reference output became a
    /// member (spec S252): their recall leaves it alone.
    presets_leaving_reference: BTreeSet<String>,
    /// The preset recalled, saved or updated last (spec S264).
    picked_preset: Option<String>,
    /// The highest zone and preset ID numbers given out (spec S245, S251).
    last_zone_id: u64,
    last_preset_id: u64,
    /// What the preset notice says (spec S265).
    preset_notice: Option<PresetNoticeCause>,
    /// The members the latest recall switched on, while they start.
    recall_watch: Option<RecallWatch>,
    gate: AutoStartGate,
    notices: Notices<NoticeSubject, Posted>,
    /// Cast speakers another app took over, until the user switches one on
    /// (spec S246): dismissing the notice doesn't free them.
    taken_over_cast: BTreeSet<String>,
    next_notice: u64,
    /// What the double-audio notice showing is about.
    heard_twice: Option<HeardTwiceSubject>,
    /// The outputs named in a double-audio notice the user dismissed, by
    /// source UI ID, until that app quits.
    heard_twice_dismissed: BTreeMap<String, BTreeSet<String>>,
    /// The double-audio notice's offer to add a silent output, and its
    /// install while one runs.
    silent_output: SilentInstall,
    equalizer: EqSettings,
    /// The equalizer curves the user saved (spec S270).
    equalizer_curves: Vec<UserCurve>,
    /// Polls since the sources were last listed.
    polls: u32,
    /// The local time now, as a notice shows it.
    clock: fn() -> String,
    /// The debug log; it writes nothing unless `AUDIOSYNC_DEBUG=1`.
    log: DebugLog,
    master_move: Option<MasterMove>,
    /// The level the master's unmute brings back, as the windows last kept it (S489).
    master_unmute: Option<f64>,
    /// Where the settings are kept.
    settings_file: SettingsFile,
    /// The settings as last read or written: the file holds them.
    saved: Settings,
    /// The settings file is of a format older than the local delay model:
    /// its delays are migrated once an output list is in (spec S180), and
    /// nothing is saved before.
    delays_to_migrate: bool,
    /// Save the settings at the next chance even if they look unchanged:
    /// the file is in an older format.
    must_save: bool,
    /// The window settings were replaced by a file read after launch, and
    /// the window hasn't shown them yet.
    view_restored: bool,
    /// AirPlay speakers saved as on that the backend couldn't switch on at
    /// launch (no AirPlay sender): their saved settings stay as they are.
    airplay_unrestored: BTreeSet<String>,
    /// The last fold of each output the presets took, and their rows of that
    /// output before it, by preset (S516).
    preset_folds: BTreeMap<String, (RowFold, BTreeMap<String, f64>)>,
    /// The Cast speaker saved as on that stays saved so without a Cast
    /// sender (C112).
    cast_unrestored: Option<String>,
    /// The settings whose last save failed; its notice was posted then,
    /// once until a save works again. They are tried again after a change,
    /// every [`SAVE_RETRY_POLLS`] polls and at quit.
    unsaved: Option<Settings>,
    /// The save under way, one at a time; the next takes what is set by the
    /// time it ends.
    saving: Option<Saving>,
    /// [`SAVE_WAIT`] and [`QUIT_SAVE_WAIT`]; a test waits for the file
    /// however busy its machine is, unless it is about a slow disk.
    save_wait: Duration,
    quit_wait: Duration,
    /// When the quit stops waiting for a save ([`QUIT_SAVE_WAIT`]), once the
    /// devices are back.
    quit_by: Option<Instant>,
    /// The Cast speakers file being written, and where its answer comes.
    cast_saving: Option<(String, Receiver<io::Result<()>>)>,
    /// The Cast memory as last read: the backend's shut-down takes its own
    /// along, before the quit's last save.
    cast_memory: Option<String>,
    /// The Cast speakers file's last write failed, so its notice stays
    /// after a settings save that works.
    cast_unsaved: bool,
    /// Polls left until [`AudioAdapter::unsaved`] is tried again.
    save_retry_wait: u32,
    /// An output listing worked at least once, so an empty list means
    /// Windows has no active output.
    outputs_known: bool,
    /// The notice that Windows has no active output was posted for the
    /// current spell without one ([`AudioAdapter::check_sound_output`]).
    no_output_noticed: bool,
    /// The Google Cast speaker whose notice says the AirPlay speakers play
    /// ahead of it, and by how many tenths of a second
    /// ([`AudioAdapter::check_airplay_ahead`]); a dismissed one comes back
    /// only when that changes.
    ahead_noticed: Option<(String, u32)>,
    /// The outputs waiting for a device another app holds
    /// ([`BackendEvent::OutputBusy`]), by endpoint ID: their rows say so
    /// rather than show them playing.
    busy: BTreeSet<String>,
    /// The AirPlay speakers AudioSync keeps trying to reach, that wait for
    /// an AirPlay 2 place or for PTP ([`BackendEvent::AirPlayTrouble`]) or
    /// for their announcement ([`BackendEvent::AirPlayUnannounced`]), by ID:
    /// their rows say so rather than show them playing.
    reconnecting: BTreeMap<String, Waiting>,
    /// The AirPlay and Cast speakers another sender took, by backend ID
    /// ([`BackendEvent::SpeakersTaken`]).
    taken: BTreeSet<String>,
    /// While PTP port 319 or 320 is taken (from
    /// [`BackendEvent::AirPlayPtpPortsTaken`] to
    /// [`BackendEvent::AirPlayPtpFree`]), the speakers refused for PTP
    /// timing whose refusal raised the port notice: each raises it once, so a
    /// dismissed notice comes back for the next speaker refused.
    ptp_taken: Option<BTreeSet<String>>,
    /// The listed AirPlay speakers off because they need PTP timing: while
    /// one is, a speaker that plays leaves the port notice shown (S358).
    ptp_off: BTreeSet<String>,
    /// A speaker played since the latest port clash report.
    ptp_played: bool,
    /// The windows' own settings.
    view: ViewSettings,
    /// The AirPlay 2 flag of this launch (spec S312): the AirPlay 2 path is
    /// on whatever `AUDIOSYNC_AIRPLAY2` says.
    airplay2_auto: bool,
    /// Whether `AUDIOSYNC_AIRPLAY2` turns the sender's AirPlay 2 path on this
    /// launch.
    airplay2_at_launch: bool,
    /// `AUDIOSYNC_AIRPLAY2`, which turns the sender's AirPlay 2 path on with
    /// the flag off.
    airplay2_switch_env: Option<String>,
    /// What a session does when the app it captures quits (spec S227).
    when_source_quits: WhenSourceQuits,
    /// Settings > Resume Playback After Sleep (spec S465).
    resume_after_sleep: bool,
    /// Release speakers when nothing plays, and after how many minutes
    /// (S483): Settings > Auto-disconnect AirPlay and Cast.
    release_when_quiet: bool,
    release_minutes: u32,
    /// The microphone calibration running, or letting its cut-off sweep
    /// play out.
    calibration_run: Option<CalibrationRun>,
    /// What the rows show of the last calibration.
    calibration: calibration::Status,
    calibrate_all: CalibrateAll,
    /// A speaker was on at some point in the running session (S162).
    had_speaker: bool,
    /// Nothing was saved before this launch: the first listing with a
    /// built-in output switches it on, once (S162).
    first_install: bool,
}

impl<A: AudioBackend> AudioAdapter<A> {
    /// The adapter over `audio`, stopped, with the sources and outputs listed
    /// now and nothing saved. `clock` gives the time a notice shows; what
    /// happens goes to `log`.
    #[cfg(test)]
    pub fn new(audio: A, clock: fn() -> String, log: DebugLog) -> AudioAdapter<A> {
        AudioAdapter::with_settings(audio, clock, log, SettingsFile::in_memory())
    }

    /// [`AudioAdapter::launched`] with auto-connect as the settings mark it.
    #[cfg(test)]
    pub fn with_settings(
        audio: A,
        clock: fn() -> String,
        log: DebugLog,
        settings_file: SettingsFile,
    ) -> AudioAdapter<A> {
        AudioAdapter::launched(audio, clock, log, settings_file.load(), settings_file, None)
    }

    /// The adapter over `audio` with the settings `read` from
    /// `settings_file`, stopped unless an auto-connect speaker is there, with
    /// the sources and outputs listed now. `clock` gives the time a notice
    /// shows; what happens goes to `log`. With `skip_auto_connect`, the
    /// variable that asked for it, no speaker is switched on by itself in
    /// this run and nothing is saved.
    pub fn launched(
        mut audio: A,
        clock: fn() -> String,
        log: DebugLog,
        read: (Settings, settings::Loaded),
        settings_file: SettingsFile,
        skip_auto_connect: Option<&'static str>,
    ) -> AudioAdapter<A> {
        let (saved, loaded) = read;
        // A file freed since the restore read it gets no later read (S212).
        audio.restore_after_late_read();
        if let (Some(path), None) = (settings_file.path(), skip_auto_connect) {
            audio.set_level_saver(settings::level_saver(path.to_path_buf()));
        }
        let settings_file_has_path = settings_file.path().is_some();
        if settings_file_has_path {
            log.log(|| format!("settings: {loaded}"));
            if let settings::Loaded::Read {
                unreadable,
                dropped,
                ..
            } = &loaded
            {
                for field in unreadable {
                    log.log(|| format!("settings: field {field} unreadable, using default"));
                }
                for entry in dropped {
                    log.log(|| format!("settings: entry {entry} unreadable, dropped"));
                }
            }
        } else {
            log.log(|| "settings: no app data folder; kept until AudioSync quits".to_owned());
        }
        let mut adapter = AudioAdapter {
            audio,
            sources: vec![SourceInfo {
                id: SourceId::WholeSystem,
                name: WHOLE_SYSTEM_NAME.to_owned(),
                executable: String::new(),
                channels: 0,
                hands_free: false,
            }],
            chosen: Chosen::WholeSystem,
            mix_mode: MixMode::Only,
            last_mix: None,
            mix_ran_last: Vec::new(),
            listed: BTreeSet::new(),
            names: BTreeMap::new(),
            nameless: BTreeSet::new(),
            kinds: BTreeMap::new(),
            saved_kinds: BTreeMap::new(),
            products: BTreeMap::new(),
            saved_products: BTreeMap::new(),
            left_behind: BTreeSet::new(),
            airplay_listed: BTreeSet::new(),
            airplay_on_by_hand: BTreeSet::new(),
            airplay_refused: BTreeMap::new(),
            from_phone: false,
            streamed: false,
            airplay_quiet_polls: 0,
            airplay_names: BTreeMap::new(),
            cast_names: BTreeMap::new(),
            cast_quiet_polls: 0,
            cast_file: None,
            cast_saved: None,
            cast_file_checked: false,
            cast_unread_at_launch: false,
            cast_addresses: Vec::new(),
            cast_found_ids: BTreeMap::new(),
            cast_probe: cast_address::answers,
            auto_connect: BTreeSet::new(),
            auto_connect_skipped: skip_auto_connect.is_some(),
            hidden: Vec::new(),
            input_pairs: BTreeMap::new(),
            switched_from: None,
            custom_names: SpeakerNames::default(),
            groups: Vec::new(),
            zones: Zones::default(),
            presets: Vec::new(),
            presets_leaving_reference: BTreeSet::new(),
            picked_preset: None,
            last_zone_id: 0,
            last_preset_id: 0,
            preset_notice: None,
            recall_watch: None,
            gate: AutoStartGate::default(),
            notices: Notices::new(),
            taken_over_cast: BTreeSet::new(),
            next_notice: 1,
            heard_twice: None,
            heard_twice_dismissed: BTreeMap::new(),
            silent_output: SilentInstall::default(),
            equalizer: EqSettings::default(),
            equalizer_curves: Vec::new(),
            polls: 0,
            clock,
            log,
            master_move: None,
            master_unmute: None,
            settings_file,
            saved: Settings::default(),
            delays_to_migrate: matches!(
                loaded,
                settings::Loaded::Read { version, .. } if version < settings::OFFSETS_VERSION
            ),
            must_save: false,
            view_restored: false,
            airplay_unrestored: BTreeSet::new(),
            preset_folds: BTreeMap::new(),
            cast_unrestored: None,
            unsaved: None,
            cast_unsaved: false,
            save_retry_wait: 0,
            saving: None,
            save_wait: if cfg!(test) { TESTS_WAIT } else { SAVE_WAIT },
            quit_wait: if cfg!(test) {
                TESTS_WAIT
            } else {
                QUIT_SAVE_WAIT
            },
            quit_by: None,
            cast_saving: None,
            cast_memory: None,
            outputs_known: false,
            no_output_noticed: false,
            ahead_noticed: None,
            busy: BTreeSet::new(),
            reconnecting: BTreeMap::new(),
            taken: BTreeSet::new(),
            ptp_taken: None,
            ptp_off: BTreeSet::new(),
            ptp_played: false,
            view: ViewSettings::default(),
            airplay2_auto: crate::audio::airplay::airplay2_auto_on(),
            airplay2_at_launch: false,
            airplay2_switch_env: crate::audio::airplay::airplay2_switch_env(),
            when_source_quits: WhenSourceQuits::SwitchToSystem,
            resume_after_sleep: false,
            release_when_quiet: false,
            release_minutes: audiosync_core::policy::on_demand::DEFAULT_RELEASE_MINUTES,
            calibration_run: None,
            calibration: calibration::Status::default(),
            calibrate_all: CalibrateAll::default(),
            had_speaker: false,
            first_install: loaded == settings::Loaded::NoFile
                && settings_file_has_path
                && skip_auto_connect.is_none(),
        };
        let had_groups = matches!(
            loaded,
            settings::Loaded::Read { version, .. } if version < settings::ZONES_VERSION
        );
        adapter.restore(saved);
        if let Some(var) = skip_auto_connect {
            adapter.log.log(|| {
                format!(
                    "auto-connect: skipped in this run ({var} with {}=1); speakers saved as on \
                     stay off, and nothing is saved until the next launch",
                    crate::debug_log::ENV_VAR
                )
            });
        }
        // The first launch with zones says what became of the groups, once:
        // the next save marks them migrated.
        if had_groups && !adapter.zones.list().is_empty() {
            adapter.post(NoticeSubject::Zones, NoticeMessage::GroupsBecameZones);
        }
        // Settings ignored at launch: the user is told now why the defaults
        // apply, even if they change nothing.
        adapter.keep_settings_aside(false);
        adapter.list_devices();
        adapter.log.log(|| match &adapter.chosen {
            Chosen::WholeSystem => format!("source chosen: {WHOLE_SYSTEM_NAME} (the default)"),
            chosen => format!(
                "source chosen: {} ({}), as saved",
                chosen.shown_name(),
                chosen.key()
            ),
        });
        adapter
    }

    /// Takes in the saved settings before anything is listed: the audio
    /// backend keeps each speaker's by ID, so one that isn't there yet gets
    /// them when it appears. Nothing starts streaming here; auto-connect
    /// speakers do once the first listing finds them.
    fn restore(&mut self, saved: Settings) {
        let saved = saved.with_zones_migrated().with_presets_migrated();
        self.settings_file.keep_old_presets(&saved, &self.log);
        let saved = saved.with_left_zones_read().with_presets_folded();
        // A fold before a late read changed the rows this file replaces.
        self.audio.take_row_folds();
        self.preset_folds.clear();
        self.audio.set_stored_master(saved.system_master.clone());
        self.audio.restore_in_app_master(saved.master_volume);
        self.master_unmute = saved.master_unmute;
        // Nothing came before the saved level, so it is both ends.
        let restored = self.audio.in_app_master();
        self.log
            .log(|| master_volume_line(restored, restored, MasterSource::Restore));
        self.audio.set_local_volumes(saved.local_volumes.clone());
        self.audio.restore_met_speakers(saved.met_speakers.clone());
        // A hidden speaker is never switched on, not even by the saved on-state.
        self.hidden = saved.hidden_speakers.clone();
        for (endpoint_id, pair) in &saved.input_pairs {
            self.audio.set_input_pair(endpoint_id, *pair);
        }
        // A pair chosen while the file was held (S212) stays unless the file names that input.
        self.input_pairs.extend(saved.input_pairs.clone());
        // Every system switches as the Mac does and ignores a stored `stop` (S227).
        self.when_source_quits = WhenSourceQuits::SwitchToSystem;
        self.audio.set_when_source_quits(self.when_source_quits);
        self.resume_after_sleep = saved.resume_after_sleep;
        self.audio.set_resume_after_sleep(self.resume_after_sleep);
        self.release_when_quiet = saved.release_when_quiet;
        self.release_minutes = saved.release_minutes;
        self.audio
            .set_release_when_quiet(saved.release_when_quiet.then_some(saved.release_minutes));
        if !self.delays_to_migrate {
            self.audio
                .set_airplay_adjustment(saved.airplay_adjustment_ms);
        }
        for (id, speaker) in &saved.outputs {
            // An older file's trims become offsets once the reference is
            // known ([`AudioAdapter::migrate_delays_if_due`]).
            if !self.delays_to_migrate {
                self.audio.set_output_delay(id, speaker.delay_ms);
            }
            self.audio.set_output_volume(id, speaker.volume);
            if auto_connect::switches_on(
                speaker.enabled,
                self.is_hidden(&speaker_key(id)),
                self.auto_connect_skipped,
            ) {
                // Nothing streams yet, so this only marks it on.
                let _ = self.audio.set_output_enabled(id, true);
            }
        }
        let ids = saved
            .standby_recognized
            .iter()
            .chain(&saved.standby_hint_shown);
        let marks = ids
            .map(|id| {
                let marks = StandbyMarks {
                    recognized: saved.standby_recognized.contains(id),
                    hint_shown: saved.standby_hint_shown.contains(id),
                };
                (id.clone(), marks)
            })
            .collect();
        self.audio
            .restore_airplay_standby_marks(marks, saved.standby_names.clone());
        for (id, speaker) in &saved.airplay {
            self.audio.set_airplay_volume(id, speaker.volume);
            if auto_connect::switches_on(
                speaker.enabled,
                self.is_hidden(&airplay_key(id)),
                self.auto_connect_skipped,
            ) && self.audio.set_airplay_enabled(id, true).is_err()
            {
                self.airplay_unrestored.insert(id.clone());
            }
        }
        if !self.airplay_unrestored.is_empty() {
            let count = self.airplay_unrestored.len();
            self.log.log(|| {
                format!("settings: {count} AirPlay speaker(s) stay off without an AirPlay sender")
            });
        }
        self.auto_connect = saved.auto_connect.clone();
        self.custom_names = SpeakerNames::from_saved(&saved.speaker_names);
        self.groups = saved.groups.clone();
        self.zones = Zones::from_stored(saved.speaker_zones.iter().map(|zone| Zone {
            id: zone.id.clone(),
            name: zone.name.clone(),
            members: zone.members.clone(),
            volume: zone.volume,
            member_names: zone.member_names.clone(),
        }));
        self.saved_kinds = saved.zone_member_kinds.clone();
        self.saved_products = saved.zone_member_products.clone();
        self.presets = presets::from_stored(saved.speaker_presets.iter().map(SavedPreset::preset));
        self.presets_leaving_reference = saved
            .speaker_presets
            .iter()
            .filter(|preset| !preset.reference_member)
            .map(|preset| preset.id.clone())
            .collect();
        self.last_zone_id = saved.last_zone_id;
        self.last_preset_id = saved.last_preset_id;
        self.picked_preset = saved.picked_preset.clone();
        self.push_zone_volumes(&[]);
        self.equalizer = saved.equalizer.settings();
        self.audio.set_equalizer(self.equalizer);
        self.equalizer_curves = settings::clamp_curves(&saved.equalizer_curves);
        let added = std::mem::replace(&mut self.cast_addresses, saved.cast_addresses.clone());
        for address in added {
            if !self.cast_addresses.contains(&address) {
                self.cast_addresses.push(address);
            }
        }
        self.cast_found_ids.extend(
            saved
                .cast_found_ids
                .iter()
                .filter(|(address, _)| self.cast_addresses.contains(address))
                .map(|(address, id)| (address.clone(), id.clone())),
        );
        for address in saved
            .cast_addresses
            .iter()
            .filter_map(|text| CastAddress::parse(text))
        {
            let found = self.cast_found_ids.get(&address.text()).cloned();
            self.audio.add_cast_address(address.clone());
            if let Some(id) = found {
                self.audio.set_cast_found(&address, &id);
            }
        }
        if let Some(id) = &saved.cast_on
            && auto_connect::switches_on(
                true,
                self.is_hidden(&cast_key(id)),
                self.auto_connect_skipped,
            )
            && !self.audio.turn_cast_on_when_listed(id)
        {
            self.cast_unrestored = Some(id.clone());
        }
        self.last_mix = saved
            .last_mix
            .as_ref()
            .map(|mix| mix_choice(mix.mode, mix.apps.clone()))
            .filter(|mix| matches!(mix, Chosen::Mix { .. }));
        self.chosen = match (&saved.input_device, &saved.source) {
            (None, _) if let Some(mix) = &saved.source_mix => {
                mix_choice(mix.mode, mix.apps.clone())
            }
            (Some(input), _) => Chosen::Input {
                endpoint_id: input.id.clone(),
                name: if input.name.is_empty() {
                    input.id.clone()
                } else {
                    input.name.clone()
                },
            },
            (None, SavedSource::System) => Chosen::WholeSystem,
            (None, SavedSource::App { executable, name }) => Chosen::App {
                // No process yet: the first listing finds the app if it
                // runs, by its executable.
                root_pid: 0,
                executable: executable.clone(),
                name: if name.is_empty() {
                    executable.clone()
                } else {
                    name.clone()
                },
            },
        };
        self.view = ViewSettings {
            show_virtual_devices: saved.show_virtual_devices,
            presets_list_open: saved.presets_list_open,
            appearance: saved.appearance,
            window: saved.window,
            guide: saved.guide_window,
            remote: saved.remote,
            check_updates_automatically: saved.check_updates_automatically,
            last_update_check: saved.last_update_check,
            update_record: saved.update_record.clone(),
        };
        self.airplay2_at_launch =
            crate::audio::airplay::airplay2_on(self.airplay2_switch_env.as_deref());
        self.saved = saved;
        // The stored value is ignored, which alone is no change to write (S227).
        self.saved.when_source_quits = self.when_source_quits.stored().to_owned();
        // Nor is the master for older versions, filled in where none was kept (S516).
        if let Some(master) = &mut self.saved.system_master {
            master.in_app.get_or_insert(self.saved.master_volume);
        }
    }

    /// The speakers' settings to save: the saved ones, updated with what the
    /// backend holds for the speakers listed now; `enabled` from `on` for
    /// every speaker except the `held` ones. Defaults aren't kept.
    fn merged_speakers(
        saved: &BTreeMap<String, SavedSpeaker>,
        listed: impl IntoIterator<Item = (String, SavedSpeaker)>,
        on: &[String],
        held: &BTreeSet<String>,
    ) -> BTreeMap<String, SavedSpeaker> {
        let mut speakers = saved.clone();
        for (id, speaker) in speakers.iter_mut() {
            if !held.contains(id) {
                speaker.enabled = on.contains(id);
            }
        }
        speakers.extend(listed);
        for id in on {
            speakers.entry(id.clone()).or_insert(SavedSpeaker {
                enabled: true,
                ..SavedSpeaker::default()
            });
        }
        speakers.retain(|_, speaker| !speaker.is_default());
        speakers
    }

    /// The settings as they are now, to compare with the file.
    fn current_settings(&self) -> Settings {
        let (default_unread, apps_unread) = self.audio.records_unread();
        let folds = self.audio.folds_on_their_way();
        let row = |id: &str, row: f64| {
            let fold = folds.iter().find(|fold| fold.output == id);
            fold.map_or(row, |fold| fold.own.1)
        };
        let mut presets = self.presets.clone();
        for fold in &folds {
            let last = self.preset_folds.get(&fold.output);
            Self::fold_into(&mut presets, &self.zones, last, fold);
        }
        let kept = self
            .audio
            .kept_output_settings()
            .into_iter()
            .map(|(id, settings)| {
                let speaker = SavedSpeaker {
                    enabled: settings.enabled,
                    volume: row(&id, settings.volume),
                    delay_ms: settings.delay_ms,
                };
                (id, speaker)
            });
        let outputs = Self::merged_speakers(
            &self.saved.outputs,
            kept.chain(self.audio.outputs().into_iter().map(|output| {
                let speaker = SavedSpeaker {
                    enabled: output.enabled,
                    volume: row(&output.id, output.volume),
                    delay_ms: output.delay_ms,
                };
                (output.id, speaker)
            })),
            &self.audio.enabled_outputs(),
            &BTreeSet::new(),
        );
        let airplay = Self::merged_speakers(
            &self.saved.airplay,
            self.audio.airplay_speakers().into_iter().map(|speaker| {
                let saved = SavedSpeaker {
                    enabled: speaker.enabled,
                    volume: speaker.volume,
                    delay_ms: speaker.delay_ms,
                };
                (speaker.id, saved)
            }),
            &self.audio.enabled_airplay(),
            &self.airplay_unrestored,
        );
        let (standby_recognized, standby_hint_shown, standby_names) =
            match self.audio.airplay_standby_marks() {
                Some((marks, names)) => {
                    let marked = |mark: fn(&StandbyMarks) -> bool| {
                        marks
                            .iter()
                            .filter(|(_, marks)| mark(marks))
                            .map(|(id, _)| id.clone())
                            .collect()
                    };
                    (
                        marked(|marks| marks.recognized),
                        marked(|marks| marks.hint_shown),
                        names,
                    )
                }
                None => (
                    self.saved.standby_recognized.clone(),
                    self.saved.standby_hint_shown.clone(),
                    self.saved.standby_names.clone(),
                ),
            };
        Settings {
            version: settings::VERSION,
            source: match &self.chosen {
                Chosen::WholeSystem | Chosen::Input { .. } | Chosen::Mix { .. } => {
                    SavedSource::System
                }
                Chosen::App {
                    executable, name, ..
                } => SavedSource::App {
                    executable: executable.clone(),
                    name: name.clone(),
                },
            },
            input_device: match &self.chosen {
                Chosen::Input { endpoint_id, name } => Some(SavedInput {
                    id: endpoint_id.clone(),
                    name: name.clone(),
                }),
                _ => None,
            },
            input_pairs: self.input_pairs.clone(),
            source_mix: match &self.chosen {
                Chosen::Mix { mode, apps } => Some(SavedMix {
                    mode: *mode,
                    apps: apps.clone(),
                }),
                _ => None,
            },
            last_mix: match self.kept_mix() {
                Some(Chosen::Mix { mode, apps }) => Some(SavedMix {
                    mode: *mode,
                    apps: apps.clone(),
                }),
                _ => None,
            },
            master_volume: self.master_for_older(),
            master_unmute: self.master_unmute,
            outputs,
            airplay,
            auto_connect: self.auto_connect.clone(),
            standby_recognized,
            standby_hint_shown,
            standby_names,
            speaker_names: self.custom_names.saved(),
            hidden_speakers: self.hidden.clone(),
            groups: self.groups.clone(),
            speaker_zones: self
                .zones
                .list()
                .iter()
                .cloned()
                .map(SavedZone::from)
                .collect(),
            zone_member_kinds: self.zone_member_kinds(),
            zone_member_products: self.zone_member_products(),
            speaker_zones_migrated: true,
            speaker_presets: presets
                .into_iter()
                .map(|preset| SavedPreset {
                    reference_member: !self.presets_leaving_reference.contains(&preset.id),
                    ..SavedPreset::from(preset)
                })
                .collect(),
            speaker_presets_migrated: true,
            last_zone_id: self.last_zone_id,
            last_preset_id: self.last_preset_id,
            picked_preset: self.picked_preset.clone(),
            equalizer: SavedEqualizer::from(self.equalizer),
            equalizer_curves: self.equalizer_curves.iter().map(SavedCurve::from).collect(),
            show_virtual_devices: self.view.show_virtual_devices,
            presets_list_open: self.view.presets_list_open,
            release_when_quiet: self.release_when_quiet,
            release_minutes: self.release_minutes,
            appearance: self.view.appearance,
            window: self.view.window,
            guide_window: self.view.guide,
            slim_window_applied: true,
            airplay_adjustment_ms: self.audio.airplay_adjustment(),
            when_source_quits: self.when_source_quits.stored().to_owned(),
            resume_after_sleep: self.resume_after_sleep,
            remote: self.view.remote,
            cast_addresses: self.cast_addresses.clone(),
            cast_found_ids: self.cast_found_ids.clone(),
            cast_on: self
                .audio
                .cast_on_to_save()
                .or_else(|| self.cast_unrestored.clone()),
            check_updates_automatically: self.view.check_updates_automatically,
            last_update_check: self.view.last_update_check,
            update_record: self.view.update_record.clone(),
            default_output: self
                .audio
                .default_output_record()
                .or_else(|| self.saved.default_output.clone().filter(|_| default_unread)),
            app_output: self
                .audio
                .app_output_record()
                .or_else(|| self.saved.app_output.clone().filter(|_| apps_unread)),
            local_volumes: self.audio.local_volumes(),
            system_master: self.audio.stored_master(),
            met_speakers: self.audio.met_speakers(),
            other_fields: self.saved.other_fields.clone(),
        }
        .clamped()
    }

    /// Keeps the settings file ignored at launch aside, when it can be read,
    /// and tells the user once where it is: at launch, and while it couldn't
    /// be read then, at the poll it is `due` again, every few seconds (or at
    /// the first save, [`AudioAdapter::persist`]). Returns whether the
    /// notices changed.
    fn keep_settings_aside(&mut self, due: bool) -> bool {
        if self.auto_connect_skipped {
            return false;
        }
        let kept = if due {
            self.settings_file.keep_ignored_aside_if_due()
        } else {
            self.settings_file.keep_ignored_aside()
        };
        match kept {
            Ok(Some(Retried::Read(read))) => self.restore_read_late(*read),
            Ok(Some(Retried::KeptAside(kept))) => {
                self.tell_kept_aside(&kept, "");
                true
            }
            Ok(None) => false,
            Err(error) => {
                if !due {
                    self.log.log(|| {
                        format!(
                            "settings: the file ignored at launch can't be kept aside yet \
                             ({error}); tried again every few seconds"
                        )
                    });
                }
                false
            }
        }
    }

    /// Takes in the settings of the file ignored at launch, now that it
    /// reads as settings, as if read at launch (S212): their values replace
    /// those changed since, except the AirPlay 2 path the sender started
    /// with. A running session moves to their source as a switch does, unless
    /// it already captures that app; with none running, the listed
    /// auto-connect speakers start one as at launch. The window shows them
    /// again. Returns true.
    fn restore_read_late(&mut self, (saved, loaded): (Settings, settings::Loaded)) -> bool {
        self.log.log(|| {
            format!(
                "settings: the file ignored at launch can be read now, {loaded}; its values \
                 replace those changed since launch"
            )
        });
        // Before the file's choices can start a stream.
        self.audio.restore_after_late_read();
        self.delays_to_migrate = matches!(
            loaded,
            settings::Loaded::Read { version, .. } if version < settings::OFFSETS_VERSION
        );
        let before = self.chosen.clone();
        let airplay2_at_launch = self.airplay2_at_launch;
        self.restore(saved);
        self.airplay2_at_launch = airplay2_at_launch;
        let read = std::mem::replace(&mut self.chosen, before);
        // The file keeps an app without its process, so the same app has another key.
        let same_app = matches!(
            (&read, &self.chosen),
            (Chosen::App { executable: a, .. }, Chosen::App { executable: b, .. })
                if a.eq_ignore_ascii_case(b)
        );
        // A capture the user started outlives a file app that doesn't run; the next start uses it.
        let absent_app = self.running()
            && matches!(&read, Chosen::App { executable, .. }
                if !matches!(self.audio.find_app(0, executable), Ok(Some(_))));
        if absent_app {
            self.chosen = read;
        } else if !same_app {
            self.choose(read);
        }
        if !self.running() {
            let listed: Vec<String> = self.listed.iter().cloned().collect();
            self.auto_connect(&listed);
            // Every listed AirPlay speaker counts as appearing, as at launch.
            self.airplay_listed.clear();
            self.airplay_listed();
        }
        self.view_restored = true;
        true
    }

    /// Logs that the settings file was kept aside (`when`, for the log),
    /// and tells the user once with the copy's name: their settings were
    /// replaced by the defaults.
    fn tell_kept_aside(&mut self, kept: &KeptAside, when: &str) {
        let file = kept.file_name();
        self.log.log(|| match kept {
            KeptAside::Newer(_) => {
                format!("settings: a newer AudioSync's file was kept as {file}{when}")
            }
            KeptAside::Ignored(_) => {
                format!("settings: the file ignored at launch was kept as {file}{when}")
            }
        });
        self.post(
            NoticeSubject::SettingsKeptAside,
            NoticeMessage::SettingsKeptAside {
                file,
                newer: matches!(kept, KeptAside::Newer(_)),
            },
        );
    }

    /// Writes the settings file if anything changed since it was last read
    /// or written, one write at a time and beside the window when the disk
    /// is slow ([`AudioAdapter::finish_save`]).
    /// A failed write is logged once and tried again at the next
    /// change, every [`SAVE_RETRY_POLLS`] polls and at quit; the settings
    /// stay in effect for this run, and the user is told once, until a save
    /// works again or the settings go back to the saved ones. A file ignored
    /// at launch that the save kept aside is told once too, with the copy's
    /// name. Nothing is written while an older file's delays wait for their
    /// migration. Returns whether the notices changed.
    fn persist(&mut self) -> bool {
        self.fold_presets();
        if self.delays_to_migrate || self.auto_connect_skipped {
            return false;
        }
        let mut changed = false;
        if let Some(saving) = self.saving.take() {
            changed = self.finish_save(saving, Duration::ZERO);
            if self.saving.is_some() {
                return changed;
            }
        }
        let current = self.current_settings();
        if current == self.saved && !self.must_save {
            if self.unsaved.take().is_some() {
                if !self.cast_unsaved {
                    self.notices.clear(&[NoticeSubject::SettingsFile]);
                }
                return true;
            }
            return changed;
        }
        let retry = self.unsaved.as_ref() == Some(&current);
        if retry && !self.must_save {
            self.save_retry_wait = self.save_retry_wait.saturating_sub(1);
            if self.save_retry_wait > 0 {
                return changed;
            }
        }
        self.must_save = false;
        let saving = Saving {
            answer: self.settings_file.save_beside(&current),
            settings: current,
        };
        self.finish_save(saving, self.save_wait) || changed
    }

    /// `wait`, or as long as a quit still waits for the disk.
    fn disk_wait(&self, wait: Duration) -> Duration {
        let quit = self
            .quit_by
            .map(|by| by.saturating_duration_since(Instant::now()));
        quit.unwrap_or_default().max(wait)
    }

    /// Takes in how a save ended, waiting at most `wait` for it, or as long
    /// as a quit still waits; one the disk still works on stays
    /// [`AudioAdapter::saving`]. Returns whether the notices changed.
    fn finish_save(&mut self, saving: Saving, wait: Duration) -> bool {
        let Some(saved) = data_folder::ended(&saving.answer, self.disk_wait(wait)) else {
            self.saving = Some(saving);
            return false;
        };
        let current = saving.settings;
        let retry = self.unsaved.as_ref() == Some(&current);
        if let Ok(Some(Retried::Read(read))) = saved {
            return self.restore_read_late(*read);
        }
        let mut notices_changed = saved.is_ok() == self.unsaved.is_some();
        if saved.is_ok() && self.unsaved.is_some() && !self.cast_unsaved {
            self.notices.clear(&[NoticeSubject::SettingsFile]);
        }
        let failed = saved.is_err();
        match saved {
            Ok(kept) if self.settings_file.path().is_some() => {
                if let Some(Retried::KeptAside(kept)) = kept {
                    self.tell_kept_aside(&kept, " before saving over it");
                    notices_changed = true;
                }
                self.log.log(|| "settings: saved".to_owned());
            }
            Ok(_) => {}
            Err(error) => {
                if !retry {
                    self.log.log(|| {
                        format!(
                            "settings: couldn't be saved ({error}); they last until AudioSync quits"
                        )
                    });
                }
                if notices_changed {
                    self.post(NoticeSubject::SettingsFile, NoticeMessage::SettingsNotSaved);
                }
            }
        }
        if failed {
            self.unsaved = Some(current);
            self.save_retry_wait = SAVE_RETRY_POLLS;
        } else {
            self.saved = current;
            self.unsaved = None;
        }
        notices_changed
    }

    /// Waits for a slow save no longer than the app does, but for a quit's.
    #[cfg(test)]
    pub fn wait_for_saves_as_the_app(&mut self) {
        self.save_wait = SAVE_WAIT;
    }

    /// Stands in for the check that something answers at an address.
    #[cfg(test)]
    pub fn set_cast_probe(&mut self, probe: fn(&CastAddress) -> bool) {
        self.cast_probe = probe;
    }

    /// The audio backend, to change the mock's pretend world in tests.
    #[cfg(test)]
    pub fn audio_mut(&mut self) -> &mut A {
        &mut self.audio
    }

    fn running(&self) -> bool {
        self.audio.running_source().is_some()
    }

    /// What a calibration's line about output `endpoint_id` depends on.
    fn calibration_context(&self, endpoint_id: &str) -> calibration::Context {
        let outputs = self.audio.outputs();
        calibration::Context {
            streaming: self.running(),
            reference: outputs
                .iter()
                .find(|output| output.is_reference)
                .map(|output| output.id.clone()),
            // The switch alone, as on the Mac: a speaker gone from the list
            // for a poll keeps its line (S395).
            speaker_on: self.is_enabled(endpoint_id),
        }
    }

    /// Shows `phase` for output `endpoint_id`'s calibration.
    fn show_calibration(&mut self, endpoint_id: &str, phase: calibration::Phase) {
        self.calibration = calibration::Status {
            id: Some(endpoint_id.to_owned()),
            phase,
            context: Some(self.calibration_context(endpoint_id)),
            holds_outputs: self
                .calibration_run
                .as_ref()
                .is_some_and(CalibrationRun::holds_outputs),
        };
    }

    /// Moves a Calibrate All or Measure Again on, and takes in how it ended.
    /// Returns whether what the card shows changed.
    fn tick_calibrate_all(&mut self) -> bool {
        self.stop_calibrate_all_for_zones(false);
        let Some(run) = self.calibrate_all.run.as_mut() else {
            return false;
        };
        let mut changed = run.tick(&mut self.audio, clock::now_ns());
        let finished = run.take_finished().map(|finished| {
            (
                finished,
                run.again_row(),
                run.members().to_vec(),
                run.rate(),
                run.microphone().cloned(),
            )
        });
        if !run.holds_outputs() {
            self.calibrate_all.run = None;
            changed = true;
        }
        if let Some((finished, again, members, rate, microphone)) = finished {
            self.finish_calibrate_all(finished, again, members, rate, microphone);
            changed = true;
        }
        changed
    }

    /// A whole run's results replace the card's; a Measure Again's replace
    /// its row, unless it ended early (S239).
    fn finish_calibrate_all(
        &mut self,
        finished: Finished,
        again: Option<usize>,
        members: Vec<Member>,
        rate: u32,
        microphone: Option<MicrophoneId>,
    ) {
        let name = again
            .and_then(|row| members.get(row))
            .map(|member| self.member_name(member));
        let all = &mut self.calibrate_all;
        all.endings += 1;
        let Finished { sheet, failure } = finished;
        let failed = |failure| match &name {
            Some(name) => AllPhase::AgainFailed(name.clone(), failure),
            None => AllPhase::Failed(failure),
        };
        let Some(sheet) = sheet else {
            all.phase = failed(failure.unwrap_or(Failure::Unfinished));
            return;
        };
        if again.is_none()
            && failure.is_none()
            && let Some(reason) = sheet.ended()
            && sheet
                .rows()
                .iter()
                .all(|row| matches!(row.state, RowState::Reference | RowState::NotMeasured))
        {
            all.phase = AllPhase::Ended(reason);
            return;
        }
        if again.is_none() {
            all.phase = AllPhase::Idle;
            all.sheet = Some(KeptSheet {
                sheet,
                members,
                rate,
                microphone,
                failure,
                again_ended: None,
                applied: None,
                airplay_adjustment: None,
                undone: false,
            });
            return;
        }
        all.phase = failure.map_or(AllPhase::Idle, failed);
        let Some(kept) = all.sheet.as_mut() else {
            return;
        };
        let ended = sheet.ended();
        if kept.sheet.replace(sheet) {
            // An off row measured now keeps the values it was measured from (S255).
            kept.members = members;
        } else if failure.is_none() {
            kept.again_ended = Some((
                name.unwrap_or_default(),
                ended.unwrap_or(EndReason::Cancelled),
            ));
        }
    }

    /// A zone click, or the measured zone losing a member or going, ends a
    /// run as a change of the speakers (spec S240).
    fn stop_calibrate_all_for_zones(&mut self, clicked: bool) {
        let Some(run) = self
            .calibrate_all
            .run
            .as_mut()
            .filter(|run| run.is_running())
        else {
            return;
        };
        let zone_changed = self.calibrate_all.zone.as_ref().is_some_and(|measured| {
            self.zones.get(&measured.id).is_none_or(|zone| {
                measured
                    .members
                    .iter()
                    .any(|key| !zone.members.contains(key))
            })
        });
        if clicked || zone_changed {
            run.stop(&mut self.audio, EndReason::SpeakersChanged, clock::now_ns());
        }
    }

    /// Writes a value of the results, as the speaker's delay field or the
    /// AirPlay delay field would; `None` puts back "none stored", which
    /// counts as 0 for a local or Cast speaker.
    fn write_calibrated(&mut self, members: &[Member], target: &Target, value: Option<f64>) {
        match target {
            Target::AirPlay => {
                let sender = members.iter().find(|m| m.class == Class::AirPlay);
                if let Some(adjustment) = value
                    .zip(sender)
                    .and_then(|(ms, m)| native_airplay_adjustment_ms(ms, m.sender_ms))
                {
                    self.audio.set_airplay_adjustment(adjustment);
                }
            }
            Target::Speaker(key) => {
                let Some(member) = members.iter().find(|m| m.key() == *key) else {
                    return;
                };
                let id = match member.class {
                    Class::Local => speaker_key(&member.id),
                    Class::Cast => cast_key(&member.id),
                    Class::AirPlay => return,
                };
                <Self as Backend>::set_speaker_delay(self, &id, value.unwrap_or(0.0));
            }
        }
    }

    /// A speaker's stored delay as the results read it; `None` while it
    /// isn't listed.
    fn calibrated_now(&self, class: Class, id: &str) -> Option<f64> {
        match class {
            Class::Local => self
                .audio
                .outputs()
                .into_iter()
                .find(|output| output.id == id)
                .map(|output| output.delay_ms),
            Class::Cast => self
                .audio
                .cast_speakers()
                .into_iter()
                .find(|cast| cast.id == id)
                .map(|cast| cast.offset_ms),
            Class::AirPlay => self.airplay_delay_ms(),
        }
    }

    /// While `applying`, a reference or a measured speaker's delay that
    /// changed since the run refuses Apply and the results stay (S238).
    /// Undo goes once a value Apply wrote changed since (Undo would undo it).
    /// Returns whether the card changed.
    fn follow_calibrate_all(&mut self, applying: bool) -> bool {
        if self.calibrate_all.run.is_some() {
            return false;
        }
        let Some(kept) = self.calibrate_all.sheet.as_ref() else {
            return false;
        };
        // A speaker that isn't listed can't be compared: its row stays. A
        // stored delay is a whole number, so half a millisecond is the same.
        let holds = |now: Option<f64>, then: Option<f64>| {
            now.is_none_or(|now| (now - then.unwrap_or(0.0)).abs() <= 0.5)
        };
        if let Some(applied) = &kept.applied {
            let held = applied.changes.iter().all(|change| match &change.target {
                Target::AirPlay => kept.airplay_adjustment.is_none_or(|(_, written)| {
                    holds(Some(self.audio.airplay_adjustment()), Some(written))
                }),
                Target::Speaker(key) => {
                    let now = kept
                        .members
                        .iter()
                        .find(|m| m.key() == *key)
                        .and_then(|m| self.calibrated_now(m.class, &m.id));
                    holds(now, Some(change.new_ms))
                }
            });
            if held {
                return false;
            }
            self.log
                .log(|| "Calibrate All: a delay changed after Apply, Undo goes".to_owned());
            if let Some(kept) = self.calibrate_all.sheet.as_mut() {
                kept.applied = None;
                kept.airplay_adjustment = None;
            }
            return true;
        }
        if kept.sheet.applied() || kept.sheet.ended().is_some() {
            return false;
        }
        let reference = self.audio.calibration_engine().reference;
        let moved = kept
            .sheet
            .rows()
            .iter()
            .zip(&kept.members)
            .any(|(row, m)| match row.state {
                RowState::Reference => reference.as_deref() != Some(m.id.as_str()),
                // A, not L: a new L_s alone is no change, a sender that
                // stopped still compares, and a change L clamps away still counts.
                _ if m.class == Class::AirPlay => {
                    !holds(Some(self.audio.airplay_adjustment()), Some(m.adjustment_ms))
                }
                _ => !holds(self.calibrated_now(m.class, &m.id), m.offset_ms),
            });
        if !moved || !applying {
            return false;
        }
        self.log.log(|| {
            "Calibrate All: a delay or the reference changed before Apply, Apply refused".to_owned()
        });
        self.calibrate_all.phase = AllPhase::Stale;
        self.calibrate_all.endings += 1;
        true
    }

    fn member_name(&self, member: &Member) -> String {
        match member.class {
            Class::Local => self.output_name(&member.id),
            Class::AirPlay => self.airplay_name(&member.id),
            Class::Cast => self.cast_name(&member.id),
        }
    }

    fn calibrate_all_state(&self) -> CalibrateAllState {
        let all = &self.calibrate_all;
        let running = all.run.as_ref().filter(|run| run.is_running());
        let phase = match running {
            Some(run) => AllPhase::Running(self.all_progress(run)),
            None => all.phase.clone(),
        };
        let busy = all.run.is_some();
        let lineup = calibrate_all::lineup(&self.audio);
        let left_out = lineup
            .plan(&all.included)
            .1
            .into_iter()
            .map(|left| LeftOutRow {
                name: self.output_name(&left.id),
                id: left.id,
                kind: left.kind,
                included: left.included,
            })
            .collect();
        CalibrateAllState {
            phase,
            // Why it can't start now (S235).
            blocked: calibrate_all::blocked(&lineup, &all.included),
            left_out,
            other_running: self.calibration_run.is_some(),
            shown: all.shown,
            sheet: all.sheet.as_ref().map(|kept| self.sheet_state(kept, busy)),
            endings: all.endings,
            // A deleted zone's results read as Calibrate All's, as its button then runs.
            zone: all
                .zone
                .as_ref()
                .and_then(|measured| self.zones.get(&measured.id))
                .map(|zone| self.zone_sheet(zone)),
        }
    }

    fn zone_sheet(&self, zone: &zones::Zone) -> ZoneSheet {
        let off_rows = self
            .calibrate_all
            .sheet
            .as_ref()
            .map(|kept| {
                (0..kept.members.len())
                    .filter(|row| kept.sheet.is_off(*row))
                    .collect()
            })
            .unwrap_or_default();
        let listed: Vec<String> = self
            .audio
            .airplay_speakers()
            .into_iter()
            .map(|speaker| airplay_key(&speaker.id))
            .filter(|key| !self.is_hidden(key))
            .collect();
        ZoneSheet {
            name: zone.name.clone(),
            off_rows,
            airplay_moves: airplay_moves(&self.zones, &zone.id, listed.iter().map(String::as_str)),
        }
    }

    fn calibrate_all_started(
        &mut self,
        started: Result<AllRun, Failure>,
        zone: Option<MeasuredZone>,
    ) {
        let all = &mut self.calibrate_all;
        all.zone = zone;
        match started {
            Ok(run) => {
                all.phase = AllPhase::Idle;
                all.sheet = None;
                all.run = Some(run);
            }
            Err(failure) => {
                all.phase = AllPhase::Failed(failure);
                all.endings += 1;
            }
        }
    }

    /// The zone `zone` as Calibrate Zone reads it now (spec S255): its
    /// present members, and those that don't play with their stored delays.
    fn zone_scope(&self, zone: &zones::Zone) -> ZoneScope {
        let state = self.snapshot();
        let sender_ms = self.audio.airplay_adjustment_base_ms();
        let playing: Vec<String> = calibrate_all::lineup(&self.audio)
            .members
            .iter()
            .map(Member::speaker_key)
            .collect();
        let present: BTreeSet<String> = zone
            .members
            .iter()
            .filter(|key| state.speaker(key).is_some())
            .filter(|key| {
                !matches!(SpeakerKey::parse(key), Some(SpeakerKey::AirPlay(id))
                    if self.audio.airplay_holding_target(&id).is_some())
            })
            .cloned()
            .collect();
        let off = zone
            .members
            .iter()
            .filter(|key| present.contains(*key) && !playing.contains(*key))
            .filter_map(|key| {
                let (class, id, offset_ms) = match SpeakerKey::parse(key)? {
                    SpeakerKey::Local(id) => {
                        let offset = self.calibrated_now(Class::Local, &id);
                        (Class::Local, id, offset)
                    }
                    SpeakerKey::AirPlay(id) => (Class::AirPlay, id, self.airplay_delay_ms()),
                    SpeakerKey::Cast(id) => {
                        let offset = self.calibrated_now(Class::Cast, &id).filter(|ms| *ms > 0.0);
                        (Class::Cast, id, offset)
                    }
                };
                Some(Member {
                    id,
                    class,
                    offset_ms,
                    latency_ms: 0.0,
                    sender_ms,
                    adjustment_ms: self.audio.airplay_adjustment(),
                })
            })
            .collect();
        ZoneScope {
            members: zone.members.clone(),
            present,
            off,
        }
    }

    fn all_progress(&self, run: &AllRun) -> AllProgress {
        match run.progress() {
            Progress::Preparing | Progress::Ended => AllProgress::Preparing,
            Progress::Measuring {
                row,
                take,
                searching,
            } => AllProgress::Measuring {
                name: self.member_name(&run.members()[row]),
                reference: take == Take::Reference,
                take: match take {
                    Take::Sweep(n) => n,
                    Take::Reference => 1,
                },
                searching,
            },
            Progress::Estimating { .. } => AllProgress::Estimating,
        }
    }

    /// The core reads and writes L; the sheet names A, the number the
    /// AirPlay Delay field shows (S181), as the Mac's `CalibrateAllFlow.shown`.
    fn shown_airplay(shared: AirPlayShared, members: &[Member]) -> AirPlayShared {
        let Some(member) = members
            .iter()
            .find(|member| member.class == Class::AirPlay && member.offset_ms == shared.old_ms)
        else {
            return shared;
        };
        AirPlayShared {
            old_ms: Some(member.adjustment_ms),
            new_ms: shared
                .new_ms
                .and_then(|ms| native_airplay_adjustment_ms(ms, member.sender_ms)),
            ..shared
        }
    }

    fn sheet_state(&self, kept: &KeptSheet, busy: bool) -> SheetState {
        let sheet = &kept.sheet;
        // A failure ends the sheet too, as the Mac reads it (CalibrateAllFlow.swift:174).
        let open = sheet.ended().is_none() && kept.failure.is_none() && !sheet.applied();
        SheetState {
            rows: sheet
                .rows()
                .iter()
                .zip(&kept.members)
                .map(|(row, member)| SheetRow {
                    name: self.member_name(member),
                    class: row.class,
                    old_ms: row.old_ms,
                    state: row.state,
                    can_measure_again: open && row.state != RowState::Reference,
                })
                .collect(),
            airplay: sheet
                .airplay()
                .map(|shared| Self::shown_airplay(*shared, &kept.members)),
            ended: sheet.ended(),
            failure: kept.failure,
            again_ended: kept.again_ended.clone(),
            can_apply: !busy && sheet.changes().is_ok(),
            applied: sheet.applied(),
            can_undo: !busy && kept.applied.is_some(),
            undone: kept.undone,
        }
    }

    /// An ended calibration's line goes once streaming, the reference or
    /// its speaker's switch changed. Returns whether it went.
    fn follow_calibration_context(&mut self) -> bool {
        let Some(id) = self.calibration.id.clone() else {
            return false;
        };
        let next = self.calibration.following(&self.calibration_context(&id));
        let changed = next != self.calibration;
        self.calibration = next;
        changed
    }

    /// Speakers turned on, local, AirPlay and Cast, connected or not (S162).
    fn enabled_count(&self) -> usize {
        self.enabled_local() + self.enabled_network()
    }

    /// AirPlay and Google Cast speakers turned on: the session rules count
    /// them alike.
    fn enabled_network(&self) -> usize {
        let cast = self
            .audio
            .cast_speakers()
            .iter()
            .filter(|speaker| speaker.enabled)
            .count();
        self.audio.enabled_airplay().len() + cast
    }

    /// Local outputs turned on that were listed at some point in this run,
    /// connected now or not (S162). One saved as on that no listing showed
    /// since launch doesn't count: the user can't see it or switch it off,
    /// so it would keep streaming on and the notice asking for a speaker
    /// away (the old endpoint ID of a device that moved to another USB port,
    /// say). It stays on, and counts once it is listed.
    fn enabled_local(&self) -> usize {
        self.audio
            .enabled_outputs()
            .iter()
            .filter(|id| self.names.contains_key(*id))
            .count()
    }

    /// The streaming policy after `event` (S162), from the speakers on.
    fn streaming_after(&self, event: SpeakerEvent) -> StreamingAction {
        streaming_after(
            event,
            self.running(),
            self.had_speaker,
            self.enabled_local(),
            self.enabled_network(),
        )
    }

    fn is_airplay_enabled(&self, id: &str) -> bool {
        self.audio.enabled_airplay().iter().any(|on| on == id)
    }

    /// The name an AirPlay speaker shows: the user's, else the one last
    /// listed.
    fn airplay_name(&self, id: &str) -> String {
        let system = self
            .airplay_names
            .get(id)
            .cloned()
            .unwrap_or_else(|| shown_text(id));
        self.custom_names.shown(&airplay_key(id), &system)
    }

    fn is_enabled(&self, endpoint_id: &str) -> bool {
        self.audio
            .enabled_outputs()
            .iter()
            .any(|id| id == endpoint_id)
    }

    /// The name an output shows: the user's, else the one last listed.
    fn output_name(&self, endpoint_id: &str) -> String {
        let system = self
            .names
            .get(endpoint_id)
            .map_or(endpoint_id, String::as_str);
        self.custom_names.shown(&speaker_key(endpoint_id), system)
    }

    /// The channels an input device was last listed with; 0 when it isn't.
    fn listed_channels(&self, endpoint_id: &str) -> u16 {
        self.sources
            .iter()
            .find(|source| {
                matches!(&source.id, SourceId::Input { endpoint_id: id } if id == endpoint_id)
            })
            .map_or(0, |source| source.channels)
    }

    /// The pair saved for the chosen input device; 0 for any other source.
    fn chosen_input_pair(&self) -> u16 {
        match &self.chosen {
            Chosen::Input { endpoint_id, .. } => {
                self.input_pairs.get(endpoint_id).copied().unwrap_or(0)
            }
            _ => 0,
        }
    }

    /// The user picked `picked`: a new source also ends the hold of a
    /// failed automatic start.
    fn pick(&mut self, picked: Chosen) {
        if picked.key() != self.chosen.key() {
            self.gate.source_picked();
        }
        self.choose(picked);
    }

    /// Makes `picked` the source: the old one's notices go, and while
    /// streaming, capture starts again from the new one (S141, S163).
    fn choose(&mut self, picked: Chosen) {
        if picked.key() == self.chosen.key() {
            self.clear_source_notice_if_running();
            return;
        }
        self.log
            .log(|| format!("source chosen: {} ({})", picked.shown_name(), picked.key()));
        self.note_switch_from();
        self.keep_mix();
        self.chosen = picked;
        self.notices
            .clear(&[NoticeSubject::Source, NoticeSubject::Capture]);
        // Why the old source couldn't start no longer matters; that no speaker is on still does.
        self.clear_if(NoticeSubject::Start, |message| {
            !matches!(message, NoticeMessage::NoSpeaker)
        });
        // A start ends the running session by itself and keeps the AirPlay
        // speakers in the stream, restarting only their timeline (S141); a
        // stop would tear them down and connect them again.
        let switch = source_switch(self.running());
        let started = switch
            .start
            .is_some_and(|origin| self.start_session(origin));
        if switch.stop_keeping_airplay && !started && self.running() {
            self.audio.stop();
        }
    }

    /// Keeps the mix in use as the last mix, before another source replaces it.
    fn keep_mix(&mut self) {
        if matches!(self.chosen, Chosen::Mix { .. }) {
            self.last_mix = Some(self.chosen.clone());
        }
    }

    /// The last mix: the one in use, else the one kept (S354).
    fn kept_mix(&self) -> Option<&Chosen> {
        match self.chosen {
            Chosen::Mix { .. } => Some(&self.chosen),
            _ => self.last_mix.as_ref(),
        }
    }

    /// Keeps the source and pair that play now, for a switch made while
    /// streaming to go back to (S141). While an earlier switch still waits
    /// to start, the source before that one is what plays, so it stays.
    fn note_switch_from(&mut self) {
        if self.running() && !self.audio.switch_waits() {
            self.switched_from = Some(SwitchedFrom {
                chosen: self.chosen.clone(),
                pair: self.chosen_input_pair(),
            });
        }
    }

    /// A switch made while streaming couldn't start with `error`, and the
    /// audio backend started the source before it again: that one is stored
    /// again, and a notice names both, or says where to allow a blocked
    /// microphone (S141).
    fn switch_failed(&mut self, error: &BackendError) {
        let Some(from) = self.switched_from.take() else {
            return;
        };
        let pair_change = from.chosen.key() == self.chosen.key();
        let (new, old) = if pair_change {
            (
                self.pair_name(self.chosen_input_pair()),
                self.pair_name(from.pair),
            )
        } else {
            (switch_name(&self.chosen), switch_name(&from.chosen))
        };
        let message = match error {
            BackendError::MicrophoneBlocked => NoticeMessage::MicrophoneBlocked {
                source: self.chosen_name(),
            },
            _ => NoticeMessage::SwitchFailed { new, old },
        };
        self.log.log(|| {
            format!(
                "the switch to {} failed ({error}): {} plays on, {} network speaker(s) kept",
                self.chosen_name(),
                from.chosen.shown_name(),
                self.enabled_network()
            )
        });
        if let Chosen::Input { endpoint_id, .. } = &from.chosen {
            if from.pair == 0 {
                self.input_pairs.remove(endpoint_id);
            } else {
                self.input_pairs.insert(endpoint_id.clone(), from.pair);
            }
        }
        self.chosen = from.chosen;
        self.post(NoticeSubject::Source, message);
    }

    /// A channel pair of the chosen input device as the source picker
    /// names it.
    fn pair_name(&self, pair: u16) -> SwitchName {
        let endpoint_id = match &self.chosen {
            Chosen::Input { endpoint_id, .. } => endpoint_id.as_str(),
            _ => "",
        };
        let (left, right) = InputPair::offered(self.listed_channels(endpoint_id))
            .get(usize::from(pair))
            .map_or((2 * pair, 2 * pair + 1), |found| (found.left, found.right));
        SwitchName::Channels {
            first: left + 1,
            last: right + 1,
        }
    }

    /// The apps the several-apps list offers, by name as the picker sorts
    /// them: the listed apps and the checked ones and the last mix's (S354)
    /// that aren't listed, so each can still be unchecked or picked again.
    fn mix_apps(&self) -> Vec<MixApp> {
        let checked = mix_checked(&self.chosen, mix_mode(&self.chosen, self.mix_mode));
        let is_checked = |executable: &str| {
            checked
                .iter()
                .any(|app| app.executable.eq_ignore_ascii_case(executable))
        };
        let mut apps: Vec<MixApp> = Vec::new();
        for source in &self.sources {
            if matches!(source.id, SourceId::App { .. })
                && !source.executable.is_empty()
                && !apps
                    .iter()
                    .any(|app| app.id.eq_ignore_ascii_case(&source.executable))
            {
                apps.push(MixApp {
                    id: source.executable.clone(),
                    name: source.name.clone(),
                    checked: is_checked(&source.executable),
                    running: true,
                });
            }
        }
        let kept: &[SavedMixApp] = match self.kept_mix() {
            Some(Chosen::Mix { apps, .. }) => apps,
            _ => &[],
        };
        for app in checked.iter().chain(kept) {
            if !apps
                .iter()
                .any(|listed| listed.id.eq_ignore_ascii_case(&app.executable))
            {
                apps.push(MixApp {
                    id: app.executable.clone(),
                    name: if app.name.is_empty() {
                        app.executable.clone()
                    } else {
                        app.name.clone()
                    },
                    checked: is_checked(&app.executable),
                    running: false,
                });
            }
        }
        apps.sort_by(|a, b| compare_app_names(&a.name, &b.name).then_with(|| a.id.cmp(&b.id)));
        apps
    }

    fn chosen_name(&self) -> String {
        self.chosen.shown_name()
    }

    /// The chosen source as the source notices name it.
    fn chosen_notice_name(&self) -> SourceName {
        self.chosen
            .notice_name()
            .unwrap_or_else(|| SourceName::Named(self.chosen_name()))
    }

    /// The chosen source as the quit notices name it: for an "only these"
    /// mix, the app that ran last, as on the Mac (S227).
    fn quit_notice_name(&self) -> SourceName {
        if let Chosen::Mix {
            mode: MixMode::Only,
            apps,
        } = &self.chosen
        {
            let ran: Vec<SavedMixApp> = apps
                .iter()
                .filter(|app| {
                    self.mix_ran_last
                        .iter()
                        .any(|executable| executable.eq_ignore_ascii_case(&app.executable))
                })
                .cloned()
                .collect();
            match mix_names(&ran).as_slice() {
                [] => {}
                [one] => return SourceName::Named(one.clone()),
                several => return SourceName::Apps(several.to_vec()),
            }
        }
        self.chosen_notice_name()
    }

    /// Posts a notice, replacing an older one about the same subject.
    fn post(&mut self, subject: NoticeSubject, message: NoticeMessage) {
        if self.fold_into_preset_notice(&subject, &message) {
            return;
        }
        self.log
            .log(|| format!("notice about {subject:?}: {message:?}"));
        let id = self.next_notice;
        self.next_notice += 1;
        let time = (self.clock)();
        self.notices.post(subject, Posted { id, message, time });
    }

    /// Clears the notice about `subject` if `kind` holds for what it says.
    fn clear_if(&mut self, subject: NoticeSubject, kind: fn(&NoticeMessage) -> bool) {
        if self.notices.get(&subject).is_some_and(|p| kind(&p.message)) {
            self.notices.clear(&[subject]);
        }
    }

    /// Clears what a speaker's reconnecting or waiting showed once it ends
    /// (S222).
    fn end_reconnect_notice(&mut self, id: &str, end: NoticeEnd) {
        match notice_clear(end) {
            NoticeClear::All => {
                self.notices.clear(&[airplay_subject(id)]);
            }
            NoticeClear::Reconnecting => self.clear_if(airplay_subject(id), |message| {
                matches!(message, NoticeMessage::AirPlayRetrying { .. })
            }),
        }
    }

    fn start_airplay_again(&mut self) {
        // A new sender binds the PTP ports anew and reports a clash itself.
        self.ptp_taken = None;
        self.ptp_off.clear();
        self.ptp_played = false;
        let subjects: Vec<_> = sender_notices_cleared(SenderNews::Starts)
            .iter()
            .map(|&notice| sender_subject(notice))
            .collect();
        self.notices.clear(&subjects);
        self.audio.retry_airplay();
        self.take_events();
    }

    /// Whether AirPlay discovery has run for 20 seconds without finding a
    /// speaker. Never while it is dead: the AirPlay notice and its Retry
    /// say so then.
    fn airplay_none_found(&self) -> bool {
        self.airplay_quiet_polls >= NONE_FOUND_POLLS
    }

    /// Whether AirPlay discovery runs with no speaker listed, short of the
    /// 20 seconds after which [`Self::airplay_none_found`] holds.
    fn airplay_searching(&self) -> bool {
        (1..NONE_FOUND_POLLS).contains(&self.airplay_quiet_polls)
    }

    /// The speaker list's note about Google Cast discovery.
    fn cast_list(&self) -> CastList {
        match self.audio.cast_discovery() {
            // Without a host the search never started, as on the Mac.
            CastDiscovery::Off => CastList::Failed,
            // A dead browser leaves browsed rows listed; the Mac keeps only these two (S339).
            CastDiscovery::Failed
                if self.audio.cast_speakers().iter().any(|speaker| {
                    speaker.address.is_some() || speaker.status != CastStatus::Idle
                }) =>
            {
                CastList::Quiet
            }
            CastDiscovery::Failed => CastList::Failed,
            CastDiscovery::Browsing if !self.audio.cast_speakers().is_empty() => CastList::Quiet,
            CastDiscovery::Browsing if self.cast_quiet_polls >= NONE_FOUND_POLLS => {
                CastList::NoneFound
            }
            CastDiscovery::Browsing => CastList::Searching,
        }
    }

    /// Counts one more poll of Cast discovery without a Cast speaker, or
    /// starts over; returns whether the speaker list's note changed.
    fn count_cast_quiet(&mut self) -> bool {
        let shown = self.cast_list();
        let browsing = self.audio.cast_discovery() == CastDiscovery::Browsing;
        if browsing && self.audio.cast_speakers().is_empty() {
            self.cast_quiet_polls = self.cast_quiet_polls.saturating_add(1);
        } else {
            self.cast_quiet_polls = 0;
        }
        let shows = self.cast_list();
        if shows != shown {
            self.log
                .log(|| format!("Cast: the speaker list's note is now {shows:?}"));
        }
        shows != shown
    }

    /// Lets the double-audio notice offer to add a silent output through
    /// `platform` (docs/WINDOWS_SILENT_OUTPUT_SPEC.md).
    #[cfg_attr(
        not(windows),
        expect(dead_code, reason = "only Windows adds a silent output")
    )]
    pub fn set_silent_output(&mut self, platform: Arc<dyn SilentPlatform>) {
        self.silent_output = SilentInstall::new(platform);
    }

    /// The silent-output offer the double-audio notice shows now.
    fn silent_output_shown(&mut self) -> SilentOutput {
        let missing = self.audio.silent_output_missing();
        self.silent_output.shown(missing)
    }

    /// Takes in what a running install reported, and lists the devices and
    /// checks the routing again once it added the cable (VC36).
    fn follow_silent_output(&mut self) -> bool {
        let polled = self.silent_output.poll();
        for line in polled.lines {
            self.log.log(|| line);
        }
        if polled.changed {
            self.audio
                .silent_output_installing(self.silent_output.running());
        }
        if polled.added {
            self.list_devices();
            self.audio.silent_output_added();
        }
        if polled.changed {
            self.show_silent_output();
        }
        polled.changed
    }

    /// Puts the silent-output offer as it is now into the double-audio notice.
    fn show_silent_output(&mut self) {
        let shown = self.silent_output_shown();
        if let Some(posted) = self.notices.get_mut(&NoticeSubject::DoubleAudio)
            && let NoticeMessage::HeardTwice { silent_output, .. } = &mut posted.message
        {
            *silent_output = shown;
        }
    }

    /// Keeps the Cast speakers' offsets and formats in `path` from now on.
    /// `unread_at_launch` says the file was there but couldn't be read into
    /// the Cast memory at launch, so its first save keeps a copy aside.
    #[cfg_attr(
        all(not(os_backend), not(test)),
        expect(dead_code, reason = "only the Windows app keeps a file")
    )]
    pub fn set_cast_file(&mut self, path: Option<PathBuf>, unread_at_launch: bool) {
        self.cast_file = path;
        self.cast_saved = self.audio.cast_memory_json();
        self.cast_file_checked = false;
        self.cast_unread_at_launch = unread_at_launch;
        self.audio.set_cast_file_unread(unread_at_launch);
    }

    /// Writes the Cast speakers' offsets and formats to their file when they
    /// changed since the last write, one write at a time and beside the
    /// window, as the settings. One that can't be written gets the
    /// settings' notice: the change lasts until AudioSync quits. Returns
    /// false only when the file couldn't be kept aside or isn't written yet.
    fn save_cast_memory(&mut self) -> bool {
        if self.auto_connect_skipped {
            return true;
        }
        if let Some(json) = self.audio.cast_memory_json() {
            self.cast_memory = Some(json);
        }
        if let Some((json, answer)) = self.cast_saving.take() {
            let saved = self.finish_cast_save(json, answer, Duration::ZERO);
            // A failed one waits for the next change, or is tried again by the quit.
            if self.cast_saving.is_some() || !(saved || self.quit_by.is_some()) {
                return false;
            }
        }
        let (Some(path), Some(mut json)) = (self.cast_file.as_ref(), self.cast_memory.clone())
        else {
            return true;
        };
        if self.cast_saved.as_ref() == Some(&json) {
            // Set back to what the file holds after a failed write.
            if std::mem::take(&mut self.cast_unsaved) && self.unsaved.is_none() {
                self.notices.clear(&[NoticeSubject::SettingsFile]);
            }
            return true;
        }
        if !self.cast_file_checked {
            match keep_unread_cast_file_aside(path, self.cast_unread_at_launch) {
                Ok((kept, read_late)) => {
                    self.cast_file_checked = true;
                    self.audio.set_cast_file_unread(false);
                    if let Some(copy) = kept {
                        self.log.log(|| {
                            let file = copy.file_name().unwrap_or_default().to_string_lossy();
                            format!("Cast: the speakers' file didn't read; kept aside as {file}")
                        });
                    }
                    // Merged, not refused: the memory started empty, so whatever it holds
                    // changed since launch and wins over the file.
                    if let Some(text) = read_late {
                        self.audio.fill_cast_memory(&text);
                        json = self.audio.cast_memory_json().unwrap_or(json);
                        self.cast_memory = Some(json.clone());
                    }
                }
                // It is left alone until it can be read and kept.
                Err(error) => {
                    self.log
                        .log(|| format!("Cast: the speakers' file couldn't be kept: {error}"));
                    self.post(NoticeSubject::SettingsFile, NoticeMessage::SettingsNotSaved);
                    self.cast_unsaved = true;
                    return false;
                }
            }
        }
        let (path, text) = (path.clone(), json.clone());
        let answer =
            data_folder::beside(move || data_folder::write_atomically(&path, text.as_bytes()));
        self.finish_cast_save(json, answer, self.save_wait)
    }

    /// [`AudioAdapter::finish_save`] for the Cast speakers file. Returns
    /// whether it is written.
    fn finish_cast_save(
        &mut self,
        json: String,
        answer: Receiver<io::Result<()>>,
        wait: Duration,
    ) -> bool {
        let Some(written) = data_folder::ended(&answer, self.disk_wait(wait)) else {
            self.cast_saving = Some((json, answer));
            return false;
        };
        match written {
            Ok(()) => {
                self.cast_saved = Some(json);
                self.cast_unsaved = false;
                // The notice stays while the settings file is the one that can't be saved.
                if self.unsaved.is_none() {
                    self.notices.clear(&[NoticeSubject::SettingsFile]);
                }
                true
            }
            Err(error) => {
                self.log
                    .log(|| format!("Cast: the speakers' file couldn't be written: {error}"));
                self.post(NoticeSubject::SettingsFile, NoticeMessage::SettingsNotSaved);
                self.cast_unsaved = true;
                false
            }
        }
    }

    /// Whether a setting or zone names the speaker `key`, so the name it was
    /// last listed under stays after it leaves discovery; other names go,
    /// or every record a LAN host announces would stay until quit.
    fn key_kept(&self, key: &str) -> bool {
        self.custom_names.contains(key)
            || self.auto_connect.contains(key)
            || self.hidden.iter().any(|hidden| hidden.key == key)
            || self
                .groups
                .iter()
                .any(|group| group.members.iter().any(|member| member == key))
            || self
                .presets
                .iter()
                .any(|preset| preset.members.iter().any(|member| member.key == key))
            || self
                .zones
                .list()
                .iter()
                .any(|zone| zone.members.iter().any(|member| member == key))
    }

    /// The name a Cast speaker shows: the user's, else its system name.
    fn cast_name(&self, id: &str) -> String {
        let system = self.cast_system_name(id);
        self.custom_names
            .shown(&cast_key(id), system.as_deref().unwrap_or(id))
    }

    /// A Cast speaker's own name: its row's while listed, else the one last listed.
    fn cast_system_name(&self, id: &str) -> Option<String> {
        // Its row's name can change with no list change: leaving its zone drops the kept name (S286).
        let listed = self
            .audio
            .cast_speakers()
            .into_iter()
            .find(|speaker| speaker.id == id);
        listed
            .map(|speaker| self.cast_own_name(&speaker))
            .or_else(|| self.cast_names.get(id).cloned())
    }

    /// The user switched a Cast speaker on or off. One that can't play
    /// stays off, with a notice saying why; a second one is refused while
    /// one is on.
    fn set_cast_enabled(&mut self, id: &str, on: bool) {
        self.log.log(|| {
            let state = if on { "on" } else { "off" };
            format!("the user switched {} {state}", self.cast_name(id))
        });
        if on {
            self.notices.clear(&[NoticeSubject::Cast(id.to_owned())]);
        } else {
            self.clear_if(NoticeSubject::Cast(id.to_owned()), plays_anyway);
        }
        match self.audio.set_cast_enabled(id, on) {
            Err(problem) => self.cast_cant_play(id, problem),
            Ok(()) if on => {
                self.taken_over_cast.remove(id);
                self.start_if_switched_on();
            }
            Ok(()) => self.stop_if_idle(),
        }
        self.take_events();
    }

    /// Whether another app took Cast speaker `id` over: a zone click leaves
    /// it off (spec S246).
    fn cast_taken_over(&self, id: &str) -> bool {
        self.taken_over_cast.contains(id)
    }

    /// Adds a zone named `typed` (S150) holding `members`, each leaving the
    /// zone that held it; returns its name.
    fn add_zone(&mut self, typed: &str, members: &[String]) -> String {
        let before = self.zones.clone();
        let ids = self.zones.list().iter().map(|zone| zone.id.as_str());
        self.last_zone_id = ui_model::next_id("zone:", ids, self.last_zone_id);
        let id = format!("zone:{}", self.last_zone_id);
        let name = self
            .zones
            .new_zone(&id, &crate::speaker_names::normalized(typed), |n| {
                format!("Zone {n}")
            })
            .name
            .clone();
        for member in members {
            self.zones.move_speaker(member, &id);
        }
        self.push_moved_speakers(&before);
        name
    }

    /// Switches one zone member on or off as its own switch would, without
    /// starting or stopping streaming; a new attempt clears its notice.
    fn switch_zone_member(&mut self, key: &SpeakerKey, on: bool) {
        match key {
            SpeakerKey::Local(endpoint_id) => {
                if on {
                    self.notices.clear(&[speaker_subject(endpoint_id)]);
                }
                if self.audio.set_output_enabled(endpoint_id, on).is_err() {
                    self.output_failed(endpoint_id, true);
                }
            }
            SpeakerKey::AirPlay(id) => {
                if on {
                    self.notices.clear(&[airplay_subject(id)]);
                }
                if let Err(problem) = self.switch_airplay_by_user(id, on) {
                    self.airplay_switch_failed(id, problem);
                }
            }
            SpeakerKey::Cast(id) => {
                if on {
                    self.notices.clear(&[NoticeSubject::Cast(id.clone())]);
                } else {
                    self.clear_if(NoticeSubject::Cast(id.clone()), plays_anyway);
                }
                match self.audio.set_cast_enabled(id, on) {
                    Err(problem) => self.cast_cant_play(id, problem),
                    Ok(()) if on => {
                        self.taken_over_cast.remove(id);
                    }
                    Ok(()) => {}
                }
            }
        }
    }

    /// The ID of the preset the speakers play exactly now (spec S253, S264).
    #[cfg(test)]
    pub(crate) fn current_preset(&self) -> Option<String> {
        ui_model::current_preset(
            &self.presets,
            &self.presets_leaving_reference,
            &self.snapshot(),
        )
    }

    /// Recalls preset `id` as the core's plan says (spec S252), a full
    /// scene, and posts the preset notice or clears it (S265). Returns each
    /// stored member left off, by its shown name, with the reason; `None`
    /// for an ID no preset has.
    pub(crate) fn recall_preset(&mut self, id: &str) -> Option<Vec<(String, LeftOff)>> {
        self.recall_preset_keeping_off(id, &[])
    }

    /// The core's plan for a click on zone `id` (spec S246, S247), carried
    /// out: present members only, at most one Cast speaker, every AirPlay 2
    /// member on even when it waits for the AirPlay 2 place. The members in
    /// `keep_off` (a phone's click: they ask for a code) count as not listed
    /// and get a notice each when the zone turns on.
    fn toggle_zone_keeping_off(&mut self, id: &str, keep_off: &[String]) {
        self.stop_calibrate_all_for_zones(true);
        let state = self.snapshot();
        let Some(zone) = self.zones.get(id).cloned() else {
            return;
        };
        let in_zone = |key: &str| zone.members.iter().any(|member| member == key);
        let elsewhere = |kind: SpeakerKind| {
            state.speakers.iter().filter(move |speaker| {
                speaker.kind == kind && speaker.enabled && !in_zone(&speaker.id)
            })
        };
        let situation = Situation {
            streaming: state.running,
            cast_on_elsewhere: elsewhere(SpeakerKind::Cast).next().is_some(),
            airplay2_playing_elsewhere: state.running
                && elsewhere(SpeakerKind::AirPlay2).any(|speaker| speaker.waiting.is_none()),
        };
        let members = self.zone_member_facts(&state, &zone, keep_off);
        let facts: Vec<zones::Member> = members.iter().map(|(_, _, member)| *member).collect();
        let plan = zones::click_plan(&facts, situation);
        let turn_on = match plan.action {
            zones::ClickAction::Nothing => return,
            zones::ClickAction::TurnOn { .. } => true,
            zones::ClickAction::TurnOff => false,
        };
        self.log.log(|| {
            let switched = if turn_on { "on" } else { "off" };
            format!("the user switched zone \"{}\" {switched}", zone.name)
        });
        if turn_on {
            for text in keep_off.iter().filter(|text| zone.members.contains(text)) {
                if let (Some(key), Some(speaker)) = (SpeakerKey::parse(text), state.speaker(text)) {
                    self.post_pair_first(&key, &speaker.name);
                }
            }
        }
        let running = self.running();
        let saved = self.audio.cast_on_to_save().map(SpeakerKey::Cast);
        for ((key, on, _), step) in members.iter().zip(&plan.steps) {
            // Saved as on, a Cast member the click switches off or passes over would turn on once listed (C112).
            let passed_over = matches!(
                step,
                Step::CastLeftOff(CastLeftOff::OneCastAtATime | CastLeftOff::AnotherCastPlays)
            );
            if !on && saved.as_ref() == Some(key) && (!turn_on || passed_over) {
                self.switch_zone_member(key, false);
            }
            let switch_on = match step {
                // While streaming is off every member starts a new attempt.
                Step::On | Step::Waiting if !running || !on || yielded(&state, key) => true,
                Step::Off | Step::CastLeftOff(_) if *on => false,
                Step::CastLeftOff(reason) => {
                    self.log
                        .log(|| format!("zone \"{}\": {key} stays off ({reason:?})", zone.name));
                    continue;
                }
                _ => continue,
            };
            self.unwatch(&key.to_string());
            self.switch_zone_member(key, switch_on);
        }
        if turn_on {
            self.start_if_switched_on();
        } else {
            self.airplay_unrestored
                .retain(|id| !zone.members.contains(&airplay_key(id)));
            self.cast_unrestored = self
                .cast_unrestored
                .take()
                .filter(|id| !zone.members.contains(&cast_key(id)));
            self.stop_if_idle();
        }
        self.take_events();
    }

    /// Whether `key` is a stereo pair or home theater this launch can't play:
    /// the sender's AirPlay 2 path stays as it was at launch.
    fn needs_airplay2(&self, key: &SpeakerKey) -> bool {
        !self.airplay2_at_launch
            && !self.airplay2_auto
            && matches!(key, SpeakerKey::AirPlay(id) if is_airplay_target(id))
    }

    /// Each member of `zone` as the click plan sees it, with whether it is
    /// on; the members in `keep_off` count as not found.
    fn zone_member_facts(
        &self,
        state: &AppState,
        zone: &Zone,
        keep_off: &[String],
    ) -> Vec<(SpeakerKey, bool, zones::Member)> {
        let enabled_outputs = self.audio.enabled_outputs();
        let enabled_airplay = self.audio.enabled_airplay();
        let enabled_cast = self.audio.cast_enabled();
        zone.members
            .iter()
            .filter_map(|text| {
                let key = SpeakerKey::parse(text)?;
                let listed = state.speaker(text);
                let kind = match (&key, listed.map(|speaker| speaker.kind)) {
                    (SpeakerKey::Local(_), _) => MemberKind::Local,
                    (SpeakerKey::Cast(_), _) => MemberKind::Cast,
                    (SpeakerKey::AirPlay(_), Some(SpeakerKind::AirPlay2)) => MemberKind::AirPlay2,
                    (SpeakerKey::AirPlay(id), _) if is_airplay_target(id) => MemberKind::AirPlay2,
                    (SpeakerKey::AirPlay(_), _) => MemberKind::AirPlay,
                };
                // An unplugged output or a gone speaker stays on until its zone goes off.
                let on = match (listed, &key) {
                    (Some(speaker), _) => speaker.enabled,
                    (None, SpeakerKey::Local(id)) => enabled_outputs.contains(id),
                    (None, SpeakerKey::AirPlay(id)) => enabled_airplay.contains(id),
                    (None, SpeakerKey::Cast(id)) => enabled_cast.as_ref() == Some(id),
                };
                let member = zones::Member {
                    kind,
                    listed: listed.is_some() && !keep_off.contains(text),
                    on,
                    busy: matches!(&key, SpeakerKey::Cast(id) if self.cast_taken_over(id))
                        || listed
                            .and_then(|speaker| speaker.cast.as_ref())
                            .is_some_and(|cast| cast.offline),
                    needs_airplay2: listed.is_none() && self.needs_airplay2(&key),
                    in_target: matches!(&key, SpeakerKey::AirPlay(id)
                        if self.audio.airplay_holding_target(id).is_some()),
                };
                Some((key, on, member))
            })
            .collect()
    }

    fn post_pair_first(&mut self, key: &SpeakerKey, name: &str) {
        self.log
            .log(|| format!("web remote: {key} stays off, it asks for a code"));
        self.post(
            NoticeSubject::Speaker(key.clone()),
            NoticeMessage::PairFirst {
                speaker: name.to_owned(),
            },
        );
    }

    /// The members in `keep_off` (a phone's recall: they ask for a code)
    /// count as not found and get a notice each instead.
    fn recall_preset_keeping_off(
        &mut self,
        id: &str,
        keep_off: &[String],
    ) -> Option<Vec<(String, LeftOff)>> {
        if self.audio.loses_the_old_master() {
            for preset in &mut self.presets {
                preset.fold_master(100.0, None, &self.zones);
            }
        }
        let mut preset = self.presets.iter().find(|preset| preset.id == id)?.clone();
        self.picked_preset = Some(preset.id.clone());
        let state = self.snapshot();
        let (master, held_at) = (preset.master, preset.held_at());
        preset.members.retain(|member| {
            let speaker = state.speaker(&member.key);
            let fixed = speaker
                .and_then(|speaker| speaker.cast.as_ref())
                .is_some_and(|cast| cast.volume_fixed);
            let has_row = member.volume.is_some() && !fixed;
            !presets::stays_off(state.master.model(), master, held_at, has_row)
        });
        let mut members: Vec<(SpeakerKey, Option<f64>, String, RecallMember)> = Vec::new();
        for member in &preset.members {
            let Some(key) = SpeakerKey::parse(&member.key) else {
                continue;
            };
            let listed = state.speaker(&member.key);
            let hidden = state
                .hidden
                .iter()
                .find(|entry| entry.id == member.key && entry.present.is_some());
            let kind = match (&key, listed.map(|speaker| speaker.kind)) {
                (SpeakerKey::Local(_), _) => MemberKind::Local,
                (SpeakerKey::Cast(_), _) => MemberKind::Cast,
                (SpeakerKey::AirPlay(_), Some(SpeakerKind::AirPlay2)) => MemberKind::AirPlay2,
                (SpeakerKey::AirPlay(id), _) if is_airplay_target(id) => MemberKind::AirPlay2,
                (SpeakerKey::AirPlay(_), _) => MemberKind::AirPlay,
            };
            // A member its stereo pair or home theater holds has no row of
            // its own, but is there (spec S247).
            let in_target = matches!(&key, SpeakerKey::AirPlay(id)
                if self.audio.airplay_holding_target(id).is_some());
            let name = listed
                .map(|speaker| speaker.name.clone())
                .or_else(|| hidden.map(|entry| entry.name.clone()))
                .unwrap_or_else(|| match &key {
                    SpeakerKey::AirPlay(id) if in_target => {
                        let system = self.audio.airplay_listed_name(id);
                        self.custom_names
                            .shown(&member.key, &system.unwrap_or_else(|| shown_text(id)))
                    }
                    // As absent_members names it; empty reads "Unknown device".
                    _ => {
                        let last = match &key {
                            SpeakerKey::AirPlay(id) => self.airplay_names.get(id),
                            SpeakerKey::Local(id) => self.names.get(id),
                            SpeakerKey::Cast(id) => self.cast_names.get(id),
                        };
                        let last = last
                            .map(String::as_str)
                            .filter(|name| !name.is_empty())
                            .or_else(|| self.zones.member_name(&member.key))
                            .unwrap_or("");
                        self.custom_names.shown(&member.key, last)
                    }
                });
            if keep_off.contains(&member.key) {
                self.post_pair_first(&key, &name);
            }
            let facts = RecallMember {
                kind,
                found: (listed.is_some() || hidden.is_some() || in_target)
                    && !keep_off.contains(&member.key),
                hidden: hidden.is_some(),
                on: listed.is_some_and(|speaker| speaker.enabled),
                busy: matches!(&key, SpeakerKey::Cast(id) if self.cast_taken_over(id)),
                offline: listed
                    .and_then(|speaker| speaker.cast.as_ref())
                    .is_some_and(|cast| cast.offline),
                needs_airplay2: listed.is_none() && hidden.is_none() && self.needs_airplay2(&key),
                in_target,
                fixed_volume: listed
                    .and_then(|speaker| speaker.cast.as_ref())
                    .is_some_and(|cast| cast.volume_fixed),
                has_volume: member.volume.is_some(),
            };
            members.push((key, member.volume, name, facts));
        }
        let holding: Vec<String> = members
            .iter()
            .filter_map(|(key, ..)| match key {
                SpeakerKey::AirPlay(id) => self.audio.airplay_holding_target(id),
                _ => None,
            })
            .map(|target| airplay_key(&target.id))
            .collect();
        // An unplugged output or a gone speaker that is on goes off too.
        let mut on_now: Vec<String> = self
            .audio
            .enabled_outputs()
            .iter()
            .map(|id| speaker_key(id))
            .collect();
        on_now.extend(
            self.audio
                .enabled_airplay()
                .iter()
                .map(|id| airplay_key(id)),
        );
        on_now.extend(self.audio.cast_enabled().map(|id| cast_key(&id)));
        let others: Vec<(&str, bool, bool)> = state
            .speakers
            .iter()
            .map(|speaker| {
                let reference =
                    speaker.is_reference() && self.presets_leaving_reference.contains(&preset.id);
                (speaker.id.as_str(), speaker.enabled, reference)
            })
            .chain(
                on_now
                    .iter()
                    .filter(|key| state.speaker(key).is_none())
                    .map(|key| (key.as_str(), true, false)),
            )
            .filter(|(key, ..)| !preset.members.iter().any(|member| member.key == *key))
            .filter(|(key, ..)| !holding.iter().any(|held| held == key))
            .collect();
        let other_facts: Vec<RecallOther> = others
            .iter()
            .map(|&(_, on, reference)| RecallOther { on, reference })
            .collect();
        let facts: Vec<RecallMember> = members.iter().map(|(.., facts)| *facts).collect();
        let plan = presets::recall_plan(&facts, &other_facts, state.running);
        let left_off: Vec<(String, LeftOff)> = members
            .iter()
            .zip(&plan.steps)
            .filter_map(|((key, _, name, _), step)| match step {
                RecallStep::LeftOff(_) if keep_off.contains(&key.to_string()) => None,
                RecallStep::LeftOff(reason) => Some((name.clone(), *reason)),
                _ => None,
            })
            .collect();
        let shown: Vec<(String, PresetLeftOff)> = members
            .iter()
            .zip(&plan.steps)
            .filter_map(|((key, _, name, _), step)| match step {
                // Each has its pair-first notice instead.
                RecallStep::LeftOff(_) if keep_off.contains(&key.to_string()) => None,
                RecallStep::LeftOff(reason) => {
                    Some((name.clone(), self.left_off_reason(key, *reason)))
                }
                _ => None,
            })
            .collect();
        let keys_where = |wanted: fn(&RecallStep, &RecallMember) -> bool| -> Vec<String> {
            members
                .iter()
                .zip(&plan.steps)
                .filter(|((.., facts), step)| wanted(step, facts))
                .map(|((key, ..), _)| key.to_string())
                .collect()
        };
        let mut left_keys = keys_where(|step, _| matches!(step, RecallStep::LeftOff(_)));
        left_keys.retain(|key| !keep_off.contains(key));
        // A member that was on already isn't the recall's to report on.
        let starting = keys_where(|step, facts| {
            matches!(step, RecallStep::On | RecallStep::Waiting) && !facts.on
        });
        let nothing_changed = plan.action == RecallAction::Nothing;
        match ui_model::preset_notice(&preset.name, shown, nothing_changed) {
            Some(message) => {
                self.post(NoticeSubject::Presets, message);
                self.preset_notice = Some(PresetNoticeCause {
                    id: preset.id.clone(),
                    keys: left_keys,
                });
            }
            None => self.clear_preset_notice(),
        }
        // Set before the members switch: a start can fail at once.
        self.recall_watch = (!nothing_changed).then(|| RecallWatch {
            preset: preset.id.clone(),
            keys: starting,
            polls_left: RECALL_WATCH_POLLS,
        });
        if plan.action == RecallAction::Nothing {
            self.log.log(|| {
                format!(
                    "preset \"{}\": no stored speaker can play, nothing changes",
                    preset.name
                )
            });
            return Some(left_off);
        }
        self.log
            .log(|| format!("the user recalled preset \"{}\"", preset.name));
        // First, so nothing below makes one of them louder before it stops.
        for ((id, ..), off) in others.iter().zip(&plan.switch_off) {
            if let (true, Some(key)) = (*off, SpeakerKey::parse(id)) {
                self.switch_zone_member(&key, false);
            }
        }
        // Before any member goes on, so a speaker that starts plays at the
        // preset's master, its zone level and its own volume.
        if let Some(master) = presets::recall_master(&preset, self.audio.master_view().model()) {
            self.set_master_volume_by(master, MasterSource::Preset);
        }
        for (zone, volume) in presets::recall_zone_volumes(&preset, &self.zones) {
            self.zones.set_volume(zone, volume);
        }
        let own: Vec<(SpeakerKey, f64)> = members
            .iter()
            .zip(&plan.set_volume)
            .filter(|(_, set_volume)| **set_volume)
            .filter_map(|((key, volume, ..), _)| Some((key.clone(), (*volume)?)))
            .collect();
        self.push_zone_volumes(&own);
        // Saved as on, a Cast speaker the preset leaves out would turn on once listed (C112).
        let saved = self.audio.cast_on_to_save().map(SpeakerKey::Cast);
        if let Some(key) =
            saved.filter(|key| !preset.members.iter().any(|m| m.key == key.to_string()))
        {
            self.switch_zone_member(&key, false);
        }
        self.airplay_unrestored.retain(|id| {
            let key = airplay_key(id);
            preset.members.iter().any(|member| member.key == key)
        });
        self.cast_unrestored = self.cast_unrestored.take().filter(|id| {
            preset
                .members
                .iter()
                .any(|member| member.key == cast_key(id))
        });
        let running = self.running();
        for ((key, _, _, facts), step) in members.iter().zip(&plan.steps) {
            if matches!(step, RecallStep::On | RecallStep::Waiting)
                && (!running || !facts.on || yielded(&state, key))
            {
                self.switch_zone_member(key, true);
            }
        }
        // The preamp and the equalizer switch are standing trims outside
        // every preset.
        self.equalizer.gains_db = preset.gains_db;
        self.audio.set_equalizer(self.equalizer);
        self.start_if_switched_on();
        self.take_events();
        Some(left_off)
    }

    /// Why member `key` stayed off, as the preset notice words it, with the
    /// shown name of the target it plays as part of.
    fn left_off_reason(&self, key: &SpeakerKey, reason: LeftOff) -> PresetLeftOff {
        match reason {
            LeftOff::NotFound => PresetLeftOff::NotFound,
            LeftOff::Hidden => PresetLeftOff::Hidden,
            LeftOff::NeedsAirPlay2 => PresetLeftOff::NeedsAirPlay2,
            LeftOff::Busy => PresetLeftOff::Busy,
            LeftOff::Offline => PresetLeftOff::Offline,
            LeftOff::InTarget => {
                let target = match key {
                    SpeakerKey::AirPlay(id) => self.audio.airplay_holding_target(id),
                    _ => None,
                };
                PresetLeftOff::InTarget(target.map_or_else(String::new, |target| {
                    self.custom_names
                        .shown(&airplay_key(&target.id), &target.name)
                }))
            }
        }
    }

    /// Takes the preset notice down.
    fn clear_preset_notice(&mut self) {
        self.notices.clear(&[NoticeSubject::Presets]);
        self.preset_notice = None;
    }

    /// The user switches speaker `key` now, by itself or in a zone: a
    /// failure is about that, not the latest recall (spec S266).
    fn unwatch(&mut self, key: &str) {
        if let Some(watch) = &mut self.recall_watch {
            watch.keys.retain(|watched| watched != key);
        }
    }

    /// The preset notice goes once its preset is current again or every
    /// member it names is on (spec S265); the recall's watch runs out.
    fn follow_preset_notice(&mut self) -> bool {
        if let Some(watch) = &mut self.recall_watch {
            watch.polls_left = watch.polls_left.saturating_sub(1);
            if watch.polls_left == 0 || watch.keys.is_empty() {
                self.recall_watch = None;
            }
        }
        let Some(cause) = &self.preset_notice else {
            return false;
        };
        if self.notices.get(&NoticeSubject::Presets).is_none() {
            self.preset_notice = None;
            return false;
        }
        let state = self.snapshot();
        let on = |key: &String| state.speaker(key).is_some_and(|speaker| speaker.enabled);
        if state.current_preset.as_deref() == Some(cause.id.as_str()) || cause.keys.iter().all(on) {
            self.clear_preset_notice();
            return true;
        }
        false
    }

    /// A member the latest recall switched on that fails to start: its
    /// line goes into the preset notice, and no notice of its own posts
    /// (spec S266). Whether `message` about `subject` went there. A Cast
    /// takeover keeps its own notice, and so does an AirPlay problem whose
    /// notice says what to do or why it can't play.
    fn fold_into_preset_notice(
        &mut self,
        subject: &NoticeSubject,
        message: &NoticeMessage,
    ) -> bool {
        let name = match message {
            NoticeMessage::CastCantPlay {
                problem: ui_model::CastProblem::TakenOver | ui_model::CastProblem::Unauthenticated,
                ..
            } => return false,
            NoticeMessage::AirPlayCantPlay {
                problem:
                    ui_model::AirPlayProblem::NeedsPassword
                    | ui_model::AirPlayProblem::NeedsPin
                    | ui_model::AirPlayProblem::StillNeedsCode
                    | ui_model::AirPlayProblem::NotAccepted
                    | ui_model::AirPlayProblem::AirPlay2NotYet
                    | ui_model::AirPlayProblem::TimingUnavailable,
                ..
            } => return false,
            NoticeMessage::CastCantPlay { speaker, .. }
            | NoticeMessage::SpeakerFailed { speaker }
            | NoticeMessage::AirPlayCantPlay { speaker, .. } => speaker,
            _ => return false,
        };
        let reason = PresetLeftOff::CantPlay;
        let key = match subject {
            NoticeSubject::Speaker(key) => key.to_string(),
            NoticeSubject::Cast(id) => SpeakerKey::Cast(id.clone()).to_string(),
            _ => return false,
        };
        let Some(watch) = &mut self.recall_watch else {
            return false;
        };
        let Some(index) = watch.keys.iter().position(|watched| *watched == key) else {
            return false;
        };
        watch.keys.remove(index);
        let id = watch.preset.clone();
        let Some(preset) = self.presets.iter().find(|preset| preset.id == id) else {
            return false;
        };
        let mut notice = NoticeMessage::PresetLeftOff {
            preset: preset.name.clone(),
            left_off: Vec::new(),
            nothing_changed: false,
        };
        let mut keys = Vec::new();
        if let Some(cause) = self.preset_notice.take().filter(|cause| cause.id == id)
            && let Some(posted) = self.notices.get(&NoticeSubject::Presets)
        {
            notice = posted.message.clone();
            keys = cause.keys;
        }
        if let NoticeMessage::PresetLeftOff { left_off, .. } = &mut notice {
            left_off.push((name.clone(), reason));
        }
        keys.push(key);
        self.log
            .log(|| format!("preset {id}: a member failed to start; the preset notice says so"));
        self.post(NoticeSubject::Presets, notice);
        self.preset_notice = Some(PresetNoticeCause { id, keys });
        true
    }

    /// What plays now as preset `id` named `name`.
    fn capture_preset(&self, id: &str, name: &str) -> Result<Preset, PresetError> {
        let preset = ui_model::capture_preset(id, name, &self.snapshot());
        let preset = preset.ok_or(PresetError::NoSpeakerOn)?;
        Ok(preset.with_master_for_older(self.master_for_older()))
    }

    /// AudioSync's own master for the settings file and a preset saved on
    /// the system volume, which older versions play at (S516).
    fn master_for_older(&self) -> f64 {
        let stored = self.audio.stored_master();
        let older = stored.and_then(|stored| stored.in_app);
        older.unwrap_or_else(|| self.audio.in_app_master())
    }

    /// Tells why a Cast speaker can't play; it is off.
    fn cast_cant_play(&mut self, id: &str, problem: CastProblem) {
        if problem == CastProblem::TakenOver {
            self.taken_over_cast.insert(id.to_owned());
        }
        let speaker = self.cast_name(id);
        self.post(
            NoticeSubject::Cast(id.to_owned()),
            NoticeMessage::CastCantPlay {
                speaker,
                problem: ui_cast_problem(problem),
            },
        );
        self.stop_if_idle();
    }

    /// A Cast speaker's own name, where the address it was added with gives
    /// way to the name its zone kept (S286).
    fn cast_own_name(&self, speaker: &CastInfo) -> String {
        let kept = (speaker.address.as_ref() == Some(&speaker.name))
            .then(|| self.zones.member_name(&cast_key(&speaker.id)))
            .flatten();
        kept.map_or_else(|| speaker.name.clone(), ToOwned::to_owned)
    }

    /// A Google Cast speaker's row.
    fn cast_speaker(&self, speaker: CastInfo) -> Speaker {
        let id = cast_key(&speaker.id);
        let system = self.cast_own_name(&speaker);
        Speaker {
            name: self.custom_names.shown(&id, &system),
            system_name: system,
            id,
            kind: SpeakerKind::Cast,
            enabled: speaker.enabled,
            volume: row_level(speaker.device_level),
            delay_ms: Some(speaker.offset_ms),
            auto_connect: false,
            availability: Availability::Open,
            paired: false,
            holds_password: false,
            holds_credentials: false,
            code_every_time: false,
            standby: false,
            refused_for_code: false,
            own_volume: speaker.volume_known.then_some(speaker.volume),
            device_volume: None,
            system_volume: None,
            waiting: if speaker.standby {
                Some(Waiting::Standby)
            } else if speaker.enabled && self.taken.contains(&speaker.id) {
                Some(Waiting::Taken)
            } else {
                (speaker.enabled && speaker.status == CastStatus::Reconnecting)
                    .then_some(Waiting::Reconnecting)
            },
            cast: Some(CastRow {
                state: match speaker.status {
                    CastStatus::Idle => CastState::Idle,
                    CastStatus::Connecting => CastState::Connecting,
                    CastStatus::Playing => CastState::Playing,
                    CastStatus::Paused => CastState::Paused,
                    CastStatus::Reconnecting => CastState::Reconnecting,
                },
                muted: speaker.muted,
                volume_fixed: speaker.volume_fixed,
                volume_step: speaker.volume_step,
                group: speaker.group.map(|group| CastGroup {
                    members: match group.members {
                        CastMembers::NotReported => CastMembers::NotReported,
                        CastMembers::Unknown => CastMembers::Unknown,
                        CastMembers::Known(members) => CastMembers::Known(
                            members
                                .into_iter()
                                .map(|member| match member.id {
                                    Some(id) => {
                                        self.custom_names.shown(&cast_key(&id), &member.name)
                                    }
                                    None => member.name,
                                })
                                .collect(),
                        ),
                    },
                }),
                added_by_address: speaker.address.is_some(),
                offline: speaker.offline,
                taken_over: self.cast_taken_over(&speaker.id),
            }),
            group: None,
            product: speaker.product,
            mic_left_out: None,
            in_target: None,
        }
    }

    /// Counts one more poll with AirPlay discovery running and no AirPlay
    /// speaker listed, or starts over; returns whether the speaker list's
    /// note that none was found showed or went.
    fn count_airplay_quiet(&mut self) -> bool {
        let shown = self.airplay_none_found();
        let searched = self.airplay_searching();
        let browsing = self.audio.airplay_browsing();
        if browsing && self.airplay_listed.is_empty() {
            self.airplay_quiet_polls = self.airplay_quiet_polls.saturating_add(1);
        } else {
            self.airplay_quiet_polls = 0;
        }
        let shows = self.airplay_none_found();
        if shows != shown {
            self.log.log(|| {
                if shows {
                    let check = if cfg!(windows) {
                        "the network and Windows Firewall"
                    } else {
                        "the network"
                    };
                    format!(
                        "AirPlay: discovery has found no receiver in 20 s; the speaker list asks to \
                         check {check}"
                    )
                } else if browsing {
                    "AirPlay: a receiver is listed; the no-receiver note goes".to_owned()
                } else {
                    "AirPlay: discovery stopped; the no-receiver note goes".to_owned()
                }
            });
        }
        shows != shown || self.airplay_searching() != searched
    }

    /// Lists the outputs and the sources again.
    fn list_devices(&mut self) {
        // A failed listing keeps the last list; the backend tries again at
        // its next poll.
        // An older file's delays are migrated before auto-connect outputs
        // start, so they start at their migrated hold-backs.
        if self.audio.list_outputs().is_ok() {
            self.outputs_known = true;
            self.migrate_delays_if_due();
        }
        self.take_events();
        self.outputs_listed();
        self.airplay_listed();
        self.refresh_sources();
        self.check_sound_output();
    }

    /// Posts the notice that the AirPlay speakers play ahead of the Google
    /// Cast speaker that is on, while the sender's delay limit keeps them
    /// from waiting for it (C77, P99), and clears it once they keep up.
    /// Returns whether the notices changed.
    fn check_airplay_ahead(&mut self) -> bool {
        let ahead_ms = self.audio.airplay_ahead_ms();
        let cast = self
            .audio
            .cast_speakers()
            .into_iter()
            .find(|speaker| speaker.enabled)
            .filter(|_| ahead_ms >= f64::from(DRIFT_TOLERANCE_MS));
        let tenths = ((ahead_ms / 100.0).round() as u32).max(1);
        let now = cast.as_ref().map(|cast| (cast.id.clone(), tenths));
        if now == self.ahead_noticed {
            return false;
        }
        if let Some((noticed, _)) = self.ahead_noticed.take() {
            self.notices.clear(&[NoticeSubject::AirPlayAhead(noticed)]);
        }
        if let Some(cast) = cast {
            self.post(
                NoticeSubject::AirPlayAhead(cast.id.clone()),
                NoticeMessage::AirPlayAheadOfCast {
                    speaker: self.custom_names.shown(&cast_key(&cast.id), &cast.name),
                    tenths,
                },
            );
        }
        self.ahead_noticed = now;
        true
    }

    /// Posts the notice that Windows has no active sound output while none
    /// is listed and an AirPlay or Cast speaker is on (apps then have
    /// nowhere to play, so nothing reaches the speaker), once each time that
    /// starts, and clears it once it ends. Returns whether the notices
    /// changed.
    fn check_sound_output(&mut self) -> bool {
        let none = self.outputs_known
            && self.audio.outputs().is_empty()
            && (!self.audio.enabled_airplay().is_empty()
                || self.audio.cast_speakers().iter().any(|c| c.enabled));
        if none == self.no_output_noticed {
            return false;
        }
        self.no_output_noticed = none;
        if none {
            self.post(NoticeSubject::SoundOutput, NoticeMessage::NoSoundOutput);
        } else {
            self.notices.clear(&[NoticeSubject::SoundOutput]);
        }
        true
    }

    /// Takes the folds of S502 into the presets' rows of those outputs
    /// (S516).
    fn fold_presets(&mut self) {
        for fold in self.audio.take_row_folds() {
            let last = self.preset_folds.get(&fold.output);
            let before = Self::fold_into(&mut self.presets, &self.zones, last, &fold);
            self.preset_folds
                .insert(fold.output.clone(), (fold, before));
        }
    }

    /// Takes `fold` into `presets`, and gives their rows from before it. One
    /// whose level a device showed later is the `last` one again: it starts
    /// from those rows, and from the row as it is where that was set since.
    fn fold_into(
        presets: &mut [Preset],
        zones: &Zones,
        last: Option<&(RowFold, BTreeMap<String, f64>)>,
        fold: &RowFold,
    ) -> BTreeMap<String, f64> {
        let last = last.filter(|(last, _)| fold.repeats(last));
        let mut before = last.map(|(_, rows)| rows.clone()).unwrap_or_default();
        let key = speaker_key(&fold.output);
        for preset in presets {
            if fold.arrival.loses_the_old_master(fold.read_back) {
                preset.fold_master(100.0, None, zones);
            }
            let mut members = preset.members.iter_mut();
            let Some(member) = members.find(|member| member.key == key) else {
                continue;
            };
            let Some(row) = member.volume else { continue };
            member.volume = Some(if let Some((last, _)) = last {
                fold.row_after(last, before.get(&preset.id).copied(), row)
            } else {
                before.insert(preset.id.clone(), row);
                fold.row(row)
            });
        }
        before
    }

    /// Takes in the outputs as last listed: remembers their names and kinds,
    /// hands what was set for a device that moved to its new endpoint ID,
    /// and switches on the auto-connect speakers that appeared.
    fn outputs_listed(&mut self) {
        let outputs = self.audio.outputs();
        let mut listed = BTreeSet::new();
        let mut appeared = Vec::new();
        let mut fresh = BTreeSet::new();
        for output in &outputs {
            if !self.listed.contains(&output.id) {
                appeared.push(output.id.clone());
                if !self.names.contains_key(&output.id) || self.left_behind.contains(&output.id) {
                    fresh.insert(output.id.clone());
                }
            }
            self.names.insert(output.id.clone(), output.name.clone());
            if output.name_read {
                self.nameless.remove(&output.id);
            } else {
                self.nameless.insert(output.id.clone());
            }
            self.kinds.insert(output.id.clone(), output.kind);
            listed.insert(output.id.clone());
        }
        self.listed = listed;
        // Listed again, an ID left behind is an output of its own once more.
        for id in &appeared {
            self.left_behind.remove(id);
        }
        self.follow_moved_outputs(&outputs, &appeared, &fresh);
        self.turn_on_first_built_in(&outputs);
        self.auto_connect(&appeared);
    }

    /// On a first install, switches on a built-in output of the first
    /// listing that has any output, and never again (S162): the Windows
    /// default when it is built in, else the reference.
    fn turn_on_first_built_in(&mut self, outputs: &[OutputInfo]) {
        if !self.first_install || outputs.is_empty() {
            return;
        }
        self.first_install = false;
        let Some(output) = outputs
            .iter()
            .find(|output| output.is_default && output.kind == OutputKind::BuiltIn)
            .or_else(|| outputs.iter().find(|output| output.is_reference))
        else {
            return;
        };
        self.log
            .log(|| format!("first install: switching on {}", output.name));
        if self.audio.set_output_enabled(&output.id, true).is_err() {
            self.output_failed(&output.id, false);
        }
    }

    /// Whether the user set anything for output `endpoint_id`: settings, an
    /// auto-connect mark, a name, a group, a zone, a preset or Hide Speaker.
    fn has_choices(&self, endpoint_id: &str) -> bool {
        let key = speaker_key(endpoint_id);
        self.audio.has_output_settings(endpoint_id)
            || self.auto_connect.contains(&key)
            || self.custom_names.contains(&key)
            || self.groups.iter().any(|group| group.members.contains(&key))
            || self.zones.zone_of(&key).is_some()
            || self
                .presets
                .iter()
                .any(|preset| preset.members.iter().any(|member| member.key == key))
            || self.is_hidden(&key)
    }

    /// Whether a gone output has something to hand over: what the user set,
    /// or that it was met, so its new ID isn't new (S515).
    fn hands_over(&self, endpoint_id: &str) -> bool {
        let met = self.audio.met_speakers();
        self.has_choices(endpoint_id)
            || met.is_some_and(|met| met.contains(&speaker_key(endpoint_id)))
    }

    /// Hands what the user set for an output that is gone to one that
    /// appeared under a new endpoint ID with nothing set, when both are most
    /// likely the same device: Windows lists a USB device plugged into
    /// another USB port under another endpoint ID. The new one must be
    /// `fresh`: an endpoint ID not listed before in this run, or one a
    /// device left behind when its settings followed it to another port (it
    /// came back). It must be the only output that appeared with its name
    /// and kind (which follows its form factor and bus). Outputs whose name
    /// Windows didn't give match nothing, on either side. And exactly one
    /// output with that name and kind, listed earlier in this run and not
    /// now, with or without anything set, or a zone member not listed in
    /// this run under its kept name and saved kind, must be gone, and have
    /// something set or be met: with two gone, the new ID could be either device. An ID a
    /// device left behind isn't another device, so it doesn't count. Names
    /// are compared without the number Windows may put before a device's
    /// name in another port or for a second one of a model
    /// ([`unnumbered`]).
    fn follow_moved_outputs(
        &mut self,
        outputs: &[OutputInfo],
        appeared: &[String],
        fresh: &BTreeSet<String>,
    ) {
        let new: Vec<&OutputInfo> = outputs
            .iter()
            .filter(|output| appeared.contains(&output.id))
            .collect();
        for output in &new {
            let own_name = unnumbered(&output.name);
            let same = |name: &str, kind: Option<&OutputKind>| {
                kind == Some(&output.kind) && unnumbered(name) == own_name
            };
            let twins = new
                .iter()
                .filter(|other| same(&other.name, Some(&other.kind)))
                .count();
            if twins > 1
                || !output.name_read
                || !fresh.contains(&output.id)
                || self.has_choices(&output.id)
            {
                continue;
            }
            let gone: Vec<String> = self
                .names
                .iter()
                .filter(|(id, name)| {
                    !self.listed.contains(*id)
                        && !self.left_behind.contains(*id)
                        && !self.nameless.contains(*id)
                        && same(name, self.kinds.get(*id))
                })
                .map(|(id, _)| id.clone())
                .chain(self.saved_kinds.iter().filter_map(|(key, kind)| {
                    let Some(SpeakerKey::Local(id)) = SpeakerKey::parse(key) else {
                        return None;
                    };
                    let name = self.zones.member_name(key)?;
                    (!self.names.contains_key(&id) && same(name, Some(kind))).then_some(id)
                }))
                .collect();
            if let [from] = gone.as_slice()
                && self.hands_over(from)
            {
                self.move_output(from, &output.id);
            }
        }
    }

    /// Moves what the user set for output `from` to output `to`: see
    /// [`AudioAdapter::follow_moved_outputs`]. `from` is forgotten, here and
    /// in the settings file, and its notice goes.
    fn move_output(&mut self, from: &str, to: &str) {
        self.log.log(|| {
            format!(
                "{} is listed under a new endpoint ID ({to}, was {from}): what was set for it \
                 follows it",
                self.output_name(to)
            )
        });
        let result = self.audio.move_output_settings(from, to);
        let (from_key, to_key) = (speaker_key(from), speaker_key(to));
        if self.auto_connect.remove(&from_key) {
            self.auto_connect.insert(to_key.clone());
        }
        self.custom_names.move_key(&from_key, &to_key);
        if let Some(entry) = self.hidden.iter_mut().find(|entry| entry.key == from_key) {
            entry.key = to_key.clone();
        }
        for group in &mut self.groups {
            if let Some(place) = group.members.iter().position(|key| *key == from_key) {
                if group.members.contains(&to_key) {
                    group.members.remove(place);
                } else {
                    group.members[place] = to_key.clone();
                }
            }
        }
        self.zones.rename_key(&from_key, &to_key);
        for preset in &mut self.presets {
            preset.rename_key(&from_key, &to_key);
        }
        self.push_zone_volumes(&[]);
        if self.saved.outputs.remove(from).is_some() {
            self.must_save = true;
        }
        self.left_behind.insert(from.to_owned());
        self.busy.remove(from);
        self.notices.clear(&[speaker_subject(from)]);
        if result.is_err() {
            self.output_failed(to, false);
        }
    }

    /// A browse found the device Cast speaker `from`, added by address, is
    /// (S341): its name, hidden entry, zone and preset entries move to `to`,
    /// where the device's own records win; with none under `from`, nothing
    /// is saved.
    fn cast_identified(&mut self, from: &str, to: &str) {
        if let Some(address) = self
            .cast_addresses
            .iter()
            .filter_map(|text| CastAddress::parse(text))
            .find(|address| address.device_id().to_string() == from)
        {
            let before = self.cast_found_ids.insert(address.text(), to.to_owned());
            self.must_save |= before.as_deref() != Some(to);
        }
        if self.taken_over_cast.remove(from) {
            self.taken_over_cast.insert(to.to_owned());
        }
        let said = NoticeSubject::Cast(from.to_owned());
        if let Some(posted) = self.notices.get(&said).cloned() {
            self.notices.clear(&[said]);
            self.notices
                .post(NoticeSubject::Cast(to.to_owned()), posted);
        }
        let (from_key, to_key) = (cast_key(from), cast_key(to));
        if !self.key_kept(&from_key) {
            return;
        }
        self.custom_names.move_key(&from_key, &to_key);
        if self.hidden.iter().any(|entry| entry.key == to_key) {
            self.hidden.retain(|entry| entry.key != from_key);
        } else if let Some(entry) = self.hidden.iter_mut().find(|entry| entry.key == from_key) {
            entry.key = to_key.clone();
        }
        self.zones.rename_key(&from_key, &to_key);
        for preset in &mut self.presets {
            preset.rename_key(&from_key, &to_key);
        }
        self.push_zone_volumes(&[]);
        self.must_save = true;
    }

    /// A sender runs, maybe one started after launch (Retry, or the restart
    /// 10 s after a failed start, S101): its stopped notice goes, and the
    /// speakers saved as on switch on as at a launch with a sender.
    fn airplay_sender_runs(&mut self) {
        for &notice in sender_notices_cleared(SenderNews::Runs) {
            self.clear_if(sender_subject(notice), |message| {
                matches!(message, NoticeMessage::AirPlayStopped)
            });
        }
        for id in std::mem::take(&mut self.airplay_unrestored) {
            if !self.is_hidden(&airplay_key(&id))
                && self.audio.set_airplay_enabled(&id, true).is_err()
            {
                self.airplay_unrestored.insert(id);
            }
        }
    }

    /// Takes in the AirPlay speakers as last listed: remembers their names,
    /// and switches on the auto-connect speakers that appeared. One that
    /// asks for a code every time and doesn't play goes off instead, when
    /// it appears (also on from the last run) and when a listed one starts
    /// asking, unless the user turned it on in this stream.
    fn airplay_listed(&mut self) {
        if self.audio.airplay_browsing() {
            self.airplay_sender_runs();
        }
        let mut listed = BTreeSet::new();
        let mut appeared = Vec::new();
        let mut asking = Vec::new();
        for speaker in self.audio.airplay_speakers() {
            let new = !self.airplay_listed.contains(&speaker.id);
            if speaker.code_every_time {
                let action = pairing_rules::every_time_listed(EveryTimeListed {
                    on: speaker.enabled,
                    playing: speaker.playing,
                    on_by_hand: self.airplay_on_by_hand.contains(&speaker.id),
                    new,
                    auto_connect: self.auto_connect.contains(&airplay_key(&speaker.id)),
                });
                if action != EveryTimeAction::Untouched {
                    asking.push((speaker.id.clone(), action));
                }
            } else if new {
                appeared.push(speaker.id.clone());
            }
            if speaker.product != ProductKind::Unknown {
                self.products
                    .insert(airplay_key(&speaker.id), speaker.product);
            }
            self.airplay_names.insert(speaker.id.clone(), speaker.name);
            listed.insert(speaker.id);
        }
        self.airplay_listed = listed;
        self.ptp_off.retain(|id| self.airplay_listed.contains(id));
        self.ptp_rows_changed();
        // One whose row went has left the sender (S222): nothing retries it.
        let gone: Vec<String> = self
            .reconnecting
            .keys()
            .filter(|id| !self.airplay_listed.contains(*id))
            .cloned()
            .collect();
        for id in gone {
            self.reconnecting.remove(&id);
            self.end_reconnect_notice(&id, NoticeEnd::LeftSender);
        }
        let mut names = std::mem::take(&mut self.airplay_names);
        let enabled = self.audio.enabled_airplay();
        let pin = self.audio.airplay_pin_prompt().map(|prompt| prompt.id);
        let password = self.audio.airplay_password_prompt().map(|prompt| prompt.id);
        names.retain(|id, _| {
            self.airplay_listed.contains(id)
                || self.saved.airplay.contains_key(id)
                || self.reconnecting.contains_key(id)
                || self.airplay_unrestored.contains(id)
                || enabled.contains(id)
                || pin.as_ref() == Some(id)
                || password.as_ref() == Some(id)
                || self.notices.get(&airplay_subject(id)).is_some()
                || self.key_kept(&airplay_key(id))
        });
        self.airplay_names = names;
        let mut switched_off = false;
        for (id, action) in asking {
            self.log.log(|| {
                format!(
                    "auto-connect: {} stays off, it asks for a code every time",
                    self.airplay_name(&id)
                )
            });
            if action == EveryTimeAction::TurnOff {
                let _ = self.audio.set_airplay_enabled(&id, false);
                switched_off = true;
            }
        }
        if switched_off {
            self.stop_if_idle();
        }
        let hits: Vec<String> = appeared
            .into_iter()
            .filter(|id| {
                let key = airplay_key(id);
                let marked = self.auto_connect.contains(&key);
                let hidden = self.is_hidden(&key);
                auto_connect::switches_on(marked, hidden, self.auto_connect_skipped)
                    && pairing_rules::auto_connects(Appeared {
                        auto_connect: marked,
                        hidden,
                        refused: self.airplay_refused.contains_key(id),
                        every_time: false,
                    })
            })
            .collect();
        if hits.is_empty() {
            return;
        }
        self.log.log(|| {
            let names: Vec<String> = hits.iter().map(|id| self.airplay_name(id)).collect();
            format!("auto-connect: switching on {}", names.join(", "))
        });
        for id in &hits {
            if !self.is_airplay_enabled(id)
                && let Err(problem) = self.audio.set_airplay_enabled(id, true)
            {
                self.airplay_cant_play(id, problem);
            }
        }
        self.note_speakers();
        if !self.running() && self.enabled_count() > 0 {
            self.start_session(StartOrigin::AutoConnect);
        }
    }

    /// The zone members neither `speakers` nor `hidden` holds, by the name
    /// the user gave them, else the one last listed, in this run or before
    /// (S286).
    fn absent_members(&self, speakers: &[Speaker], hidden: &[HiddenSpeaker]) -> Vec<AbsentMember> {
        let known = |key: &String| {
            speakers.iter().any(|speaker| speaker.id == *key)
                || hidden.iter().any(|entry| entry.id == *key)
        };
        self.zones
            .list()
            .iter()
            .flat_map(|zone| &zone.members)
            .filter(|key| !known(key))
            .map(|key| {
                let (last, kind) = match SpeakerKey::parse(key) {
                    Some(SpeakerKey::Local(id)) => (
                        self.names.get(&id),
                        self.kinds
                            .get(&id)
                            .map_or(SpeakerKind::Other, |kind| speaker_kind(*kind)),
                    ),
                    Some(SpeakerKey::AirPlay(id)) => {
                        (self.airplay_names.get(&id), SpeakerKind::AirPlay)
                    }
                    Some(SpeakerKey::Cast(id)) => (self.cast_names.get(&id), SpeakerKind::Cast),
                    None => (None, SpeakerKind::Other),
                };
                let last = last
                    .map(String::as_str)
                    .filter(|name| !name.is_empty())
                    .or_else(|| self.zones.member_name(key))
                    .unwrap_or("");
                AbsentMember {
                    id: key.clone(),
                    name: self.custom_names.shown(key, last),
                    kind,
                    product: self
                        .products
                        .get(key)
                        .or(self.saved_products.get(key))
                        .copied()
                        .unwrap_or_default(),
                    needs_airplay2: SpeakerKey::parse(key)
                        .is_some_and(|key| self.needs_airplay2(&key)),
                    in_target: match SpeakerKey::parse(key) {
                        Some(SpeakerKey::AirPlay(id)) => self
                            .audio
                            .airplay_holding_target(&id)
                            .map(|target| InTarget {
                                id: airplay_key(&target.id),
                                name: target.name,
                            }),
                        _ => None,
                    },
                }
            })
            .collect()
    }

    /// The kind of each local zone member, as listed in this run, else as
    /// saved before it.
    fn zone_member_kinds(&self) -> BTreeMap<String, OutputKind> {
        self.zones
            .list()
            .iter()
            .flat_map(|zone| &zone.members)
            .filter_map(|key| {
                let Some(SpeakerKey::Local(id)) = SpeakerKey::parse(key) else {
                    return None;
                };
                let kind = self.kinds.get(&id).or(self.saved_kinds.get(key))?;
                Some((key.clone(), *kind))
            })
            .collect()
    }

    /// The kind each network zone member last showed, in this run, else
    /// before it (P244).
    fn zone_member_products(&self) -> BTreeMap<String, ProductKind> {
        self.zones
            .list()
            .iter()
            .flat_map(|zone| &zone.members)
            .filter_map(|key| {
                let product = self.products.get(key).or(self.saved_products.get(key))?;
                Some((key.clone(), *product))
            })
            .collect()
    }

    /// Keeps with its zone the name each member was last listed under in
    /// this run (S286), so a relaunch without it still shows that name.
    fn remember_zone_names(&mut self) -> bool {
        let fresh: Vec<(String, String)> = self
            .zones
            .list()
            .iter()
            .flat_map(|zone| &zone.members)
            .filter_map(|key| {
                let name = match SpeakerKey::parse(key)? {
                    SpeakerKey::Local(id) => self.names.get(&id),
                    SpeakerKey::AirPlay(id) => self.airplay_names.get(&id),
                    SpeakerKey::Cast(id) => self.cast_names.get(&id),
                }?;
                let kept = self.zones.member_name(key);
                (!name.trim().is_empty() && kept != Some(name.as_str()))
                    .then(|| (key.clone(), name.clone()))
            })
            .collect();
        let mut changed = false;
        for (key, name) in fresh {
            changed |= self.zones.remember_name(&key, &name);
        }
        changed
    }

    /// Whether speaker `key` is hidden with Hide Speaker.
    fn is_hidden(&self, key: &str) -> bool {
        self.hidden.iter().any(|entry| entry.key == key)
    }

    /// `speakers` without the hidden ones, and the Hidden Speakers entries:
    /// a listed one by its name now, sorted by name, case-insensitively and
    /// numbers by value, then by ID.
    fn without_hidden(&self, speakers: Vec<Speaker>) -> (Vec<Speaker>, Vec<HiddenSpeaker>) {
        let (hidden_rows, listed): (Vec<Speaker>, Vec<Speaker>) = speakers
            .into_iter()
            .partition(|speaker| self.is_hidden(&speaker.id));
        let mut hidden: Vec<HiddenSpeaker> = self
            .hidden
            .iter()
            .map(|entry| {
                let row = hidden_rows.iter().find(|row| row.id == entry.key);
                HiddenSpeaker {
                    id: entry.key.clone(),
                    name: row.map_or_else(|| entry.name.clone(), |row| row.name.clone()),
                    kind_text: entry.kind.clone(),
                    present: row.map(|row| row.kind),
                }
            })
            .collect();
        hidden.sort_by(|a, b| compare_names(&a.name, &b.name).then_with(|| a.id.cmp(&b.id)));
        (listed, hidden)
    }

    /// Switches on the auto-connect speakers among `appeared`, then starts
    /// streaming once for all of them, unless the user switched streaming off,
    /// an automatic start failed (S120) or no speaker is left on.
    fn auto_connect(&mut self, appeared: &[String]) {
        let hits: Vec<&String> = appeared
            .iter()
            .filter(|id| {
                let key = speaker_key(id);
                auto_connect::switches_on(
                    self.auto_connect.contains(&key),
                    self.is_hidden(&key),
                    self.auto_connect_skipped,
                )
            })
            .collect();
        if hits.is_empty() {
            return;
        }
        self.log.log(|| {
            let names: Vec<String> = hits.iter().map(|id| self.output_name(id)).collect();
            format!("auto-connect: switching on {}", names.join(", "))
        });
        for id in hits {
            if !self.is_enabled(id) && self.audio.set_output_enabled(id, true).is_err() {
                self.output_failed(id, false);
            }
        }
        self.note_speakers();
        if !self.running() && self.enabled_count() > 0 {
            self.start_session(StartOrigin::AutoConnect);
        }
    }

    /// Lists the sources again, and follows the chosen app to its new process
    /// if it started again. Returns whether the list or the choice changed. A
    /// failed listing keeps the last list.
    fn refresh_sources(&mut self) -> bool {
        let Ok(sources) = self.audio.list_sources() else {
            return false;
        };
        let mut chosen = self.chosen.clone();
        if let Chosen::App {
            root_pid,
            executable,
            name,
        } = &mut chosen
        {
            let same_app =
                |source: &&SourceInfo| source.executable.eq_ignore_ascii_case(executable);
            let found = sources
                .iter()
                .filter(same_app)
                .find(|source| {
                    source.id
                        == SourceId::App {
                            root_pid: *root_pid,
                        }
                })
                .or_else(|| sources.iter().find(same_app));
            if let Some(SourceInfo {
                id: SourceId::App { root_pid: pid },
                name: listed_name,
                ..
            }) = found
            {
                *root_pid = *pid;
                *name = listed_name.clone();
            }
        }
        if let Chosen::Input { endpoint_id, name } = &mut chosen
            && let Some(listed) = sources.iter().find(|source| {
                matches!(&source.id, SourceId::Input { endpoint_id: id } if id == endpoint_id)
            })
        {
            name.clone_from(&listed.name);
        }
        if sources != self.sources {
            self.log.log(|| {
                let listed: Vec<String> = sources.iter().map(describe_source).collect();
                format!("sources listed: {}", listed.join("; "))
            });
        }
        if chosen.key() != self.chosen.key() {
            self.log
                .log(|| format!("the chosen app now runs as {}", chosen.key()));
        }
        let changed = sources != self.sources || chosen != self.chosen;
        self.sources = sources;
        self.chosen = chosen;
        if let Chosen::Mix {
            mode: MixMode::Only,
            apps,
        } = &self.chosen
        {
            let running: Vec<String> = apps
                .iter()
                .filter(|app| {
                    self.sources
                        .iter()
                        .any(|source| source.executable.eq_ignore_ascii_case(&app.executable))
                })
                .map(|app| app.executable.clone())
                .collect();
            if !running.is_empty() {
                self.mix_ran_last = running;
            }
        }
        changed
    }

    /// The source to start: the whole system, the chosen app where it runs
    /// now, or the chosen input device while it is connected. The app needn't
    /// play yet: capture hears it once it does.
    fn chosen_source(&mut self) -> Result<SourceId, BackendError> {
        if self.chosen == Chosen::WholeSystem {
            return Ok(SourceId::WholeSystem);
        }
        self.refresh_sources();
        if let Chosen::Mix {
            mode: MixMode::Only,
            apps,
        } = &self.chosen
        {
            // Each app where it runs now; one that doesn't is skipped.
            let mut root_pids = Vec::new();
            for app in apps {
                let listed = self.sources.iter().find_map(|source| match source.id {
                    SourceId::App { root_pid }
                        if source.executable.eq_ignore_ascii_case(&app.executable) =>
                    {
                        Some(root_pid)
                    }
                    _ => None,
                });
                let found = match listed {
                    Some(pid) => Some(pid),
                    None => {
                        self.audio
                            .find_app(0, &app.executable)?
                            .and_then(|info| match info.id {
                                SourceId::App { root_pid } => Some(root_pid),
                                _ => None,
                            })
                    }
                };
                root_pids.extend(found);
            }
            if root_pids.is_empty() {
                return Err(BackendError::SourceGone);
            }
            return Ok(SourceId::Apps {
                root_pids,
                executables: apps.iter().map(|app| app.executable.clone()).collect(),
            });
        }
        let key = self.chosen.key();
        if matches!(self.chosen, Chosen::Input { .. })
            && !self.sources.iter().any(|source| source_key(source) == key)
        {
            return Err(BackendError::InputGone);
        }
        if self
            .sources
            .iter()
            .any(|source| source.hands_free && source_key(source) == key)
        {
            return Err(BackendError::InputHandsFree);
        }
        if let Chosen::App {
            root_pid,
            executable,
            ..
        } = &self.chosen
            && !self.sources.iter().any(|source| source_key(source) == key)
        {
            // Not listed: it has no audio session right now, or it quit and
            // its process ID may belong to another program by now. The
            // process list tells which.
            let app = self
                .audio
                .find_app(*root_pid, executable)?
                .ok_or(BackendError::SourceGone)?;
            self.chosen = Chosen::from_source(&app);
            self.log.log(|| {
                format!(
                    "the chosen app runs as {}, without an audio stream yet",
                    self.chosen.key()
                )
            });
        }
        Ok(self.chosen.id())
    }

    /// Starts streaming the chosen source to the enabled outputs (S116, S119,
    /// S120). A user's start clears the notices about the last attempt.
    /// Returns whether streaming started.
    fn start_session(&mut self, origin: StartOrigin) -> bool {
        if origin == StartOrigin::User {
            self.gate.user_acted();
            self.notices.clear(&[
                NoticeSubject::Source,
                NoticeSubject::Start,
                NoticeSubject::Capture,
            ]);
        } else if !self.gate.allows(origin) {
            self.log.log(|| {
                format!(
                    "start ({origin:?}) held back: streaming was switched off, \
                     or an automatic start failed"
                )
            });
            return false;
        }
        let continuing = self.running();
        let has_speaker = self.enabled_count() > 0;
        if !starts(has_speaker, continuing, self.had_speaker, origin) {
            self.log
                .log(|| format!("start ({origin:?}) refused: no speaker is on"));
            self.post(NoticeSubject::Start, NoticeMessage::NoSpeaker);
            return false;
        }
        self.had_speaker = has_speaker || (continuing && self.had_speaker);
        self.log.log(|| {
            format!(
                "start ({origin:?}): {}, {} speaker(s) on",
                self.chosen_name(),
                self.enabled_count()
            )
        });
        let started = self
            .chosen_source()
            .and_then(|source| self.audio.start(&source));
        match started {
            Ok(()) => {
                self.notices
                    .clear(&[NoticeSubject::Start, NoticeSubject::Source]);
                // Outputs that couldn't start are reported at the next poll;
                // take them now.
                self.take_events();
                true
            }
            Err(error) => {
                self.log
                    .log(|| format!("start ({origin:?}) failed: {error}"));
                self.gate.start_failed(origin);
                self.audio.stop();
                let message = self.start_problem(&error);
                self.post(NoticeSubject::Start, message);
                false
            }
        }
    }

    /// What a notice says about a start that failed with `error`.
    fn start_problem(&self, error: &BackendError) -> NoticeMessage {
        let app = matches!(
            self.chosen,
            Chosen::App { .. }
                | Chosen::Mix {
                    mode: MixMode::Only,
                    ..
                }
        );
        match error {
            BackendError::InputGone => NoticeMessage::InputNotConnected {
                source: self.chosen_name(),
            },
            BackendError::InputHandsFree => NoticeMessage::InputHandsFree,
            BackendError::MicrophoneBlocked => NoticeMessage::MicrophoneBlocked {
                source: self.chosen_name(),
            },
            BackendError::SourceGone if app => NoticeMessage::SourceNotRunning {
                source: self.chosen_notice_name(),
            },
            BackendError::OwnProcess | BackendError::ContainsAudioSync if app => {
                NoticeMessage::SourceRefused {
                    source: self.chosen_notice_name(),
                }
            }
            _ => NoticeMessage::CaptureFailed,
        }
    }

    /// An output couldn't start, and the audio backend turned it off: tells
    /// the user, and stops streaming when nothing else is on (S69, S136).
    fn output_failed(&mut self, endpoint_id: &str, by_user: bool) {
        let reaction = reaction(&Incident::OutputStartFailed {
            uid: endpoint_id.to_owned(),
            by_user,
            enabled_left: self.enabled_count(),
        });
        if let Some(subject) = reaction.notice {
            let speaker = self.output_name(endpoint_id);
            self.post(subject, NoticeMessage::SpeakerFailed { speaker });
        }
        if reaction.stop_session && self.is_idle() {
            self.log.log(|| {
                format!(
                    "session stops: no speaker is on ({} couldn't start)",
                    self.output_name(endpoint_id)
                )
            });
            self.stop_streaming();
        }
    }

    /// Once a speaker played since the clash report, the port notice goes
    /// with the last row off for PTP timing (S358).
    fn ptp_rows_changed(&mut self) {
        if ptp_notice_clears(self.ptp_played, self.ptp_off.len()) {
            self.notices.clear(&[NoticeSubject::AirPlayPtp]);
        }
    }

    /// An AirPlay speaker can't play from AudioSync, so it is off: tells the
    /// user, and stops streaming when nothing else is on (S136).
    fn airplay_cant_play(&mut self, id: &str, problem: AirPlayProblem) {
        let message = NoticeMessage::AirPlayCantPlay {
            speaker: self.airplay_name(id),
            problem: ui_problem(problem),
        };
        self.airplay_off(id, problem, message);
    }

    /// As [`Self::airplay_cant_play`], with the notice `message`.
    fn airplay_off(&mut self, id: &str, problem: AirPlayProblem, message: NoticeMessage) {
        let reason = match problem {
            AirPlayProblem::NeedsPassword
            | AirPlayProblem::PairingNotYet
            | AirPlayProblem::NeedsPin
            | AirPlayProblem::StillNeedsCode
            | AirPlayProblem::NotAccepted
            | AirPlayProblem::PairingFailed
            | AirPlayProblem::CodeRefused => DropReason::NeedsCode,
            _ => DropReason::Unreachable,
        };
        let reaction = reaction(&Incident::SpeakerDropped {
            id: id.to_owned(),
            reason,
            enabled_left: self.enabled_count(),
        });
        if let Some(subject) = reaction.notice {
            self.post(subject, message);
        }
        if reaction.stop_session && self.is_idle() {
            self.log.log(|| {
                format!(
                    "session stops: no speaker is on ({} can't play)",
                    self.airplay_name(id)
                )
            });
            self.stop_streaming();
        }
    }

    /// The user switched an AirPlay speaker on or off. One that can't play
    /// stays off, with a notice saying why.
    fn set_airplay_enabled(&mut self, id: &str, on: bool) {
        if on
            && !self
                .audio
                .airplay_speakers()
                .iter()
                .any(|speaker| speaker.id == id)
        {
            self.log
                .log(|| format!("AirPlay speaker ({id}) isn't listed; nothing to switch on"));
            return;
        }
        self.log.log(|| {
            let state = if on { "on" } else { "off" };
            format!("the user switched {} {state}", self.airplay_name(id))
        });
        if on {
            self.end_reconnect_notice(id, NoticeEnd::SwitchedOn);
        }
        if let Err(problem) = self.switch_airplay_by_user(id, on) {
            self.airplay_switch_failed(id, problem);
            return;
        }
        if on {
            self.start_if_switched_on();
        } else {
            self.stop_if_idle();
        }
        self.take_events();
    }

    /// Switches an AirPlay speaker on or off for the user: one switched on
    /// starts an attempt, which may prompt for a password
    /// ([`AudioBackend::begin_airplay_attempt`]).
    fn switch_airplay_by_user(&mut self, id: &str, on: bool) -> Result<(), AirPlayProblem> {
        if on {
            if self.from_phone
                && let Some(&problem) = self.airplay_refused.get(id)
            {
                // No attempt to try it again (S223): it stays off, with why.
                let message = NoticeMessage::AirPlayCantPlay {
                    speaker: self.airplay_name(id),
                    problem: ui_problem(problem),
                };
                self.post(airplay_subject(id), message);
                return Ok(());
            }
            self.airplay_on_by_hand.insert(id.to_owned());
            self.airplay_refused.remove(id);
        } else {
            self.airplay_on_by_hand.remove(id);
        }
        self.audio.set_airplay_enabled(id, on)?;
        if on && !self.from_phone {
            self.audio.begin_airplay_attempt(id);
        }
        Ok(())
    }

    /// An AirPlay speaker the user switched on can't play yet: an Apple TV
    /// that asks for a PIN is paired and one that asks for a password prompts
    /// for it; any other stays off with a notice.
    fn airplay_switch_failed(&mut self, id: &str, problem: AirPlayProblem) {
        if problem == AirPlayProblem::NeedsPassword {
            self.log.log(|| {
                format!(
                    "{} asks for a password: the prompt opens",
                    self.airplay_name(id)
                )
            });
            if let Err(problem) = self.audio.ask_airplay_password(id) {
                self.airplay_cant_play(id, problem);
            }
            return;
        }
        if problem == AirPlayProblem::NeedsPin {
            self.log.log(|| {
                format!(
                    "{} needs pairing with a PIN: the pairing starts",
                    self.airplay_name(id)
                )
            });
            if let Err(problem) = self.audio.start_airplay_pairing(id) {
                self.airplay_cant_play(id, problem);
            }
            return;
        }
        if problem == AirPlayProblem::PlaysInGroup
            && let Some(target) = self.audio.airplay_holding_target(id)
        {
            let message = NoticeMessage::AirPlayPlaysInGroup {
                speaker: self.airplay_name(id),
                target: self
                    .custom_names
                    .shown(&airplay_key(&target.id), &target.name),
            };
            self.airplay_off(id, problem, message);
            return;
        }
        self.airplay_cant_play(id, problem);
    }

    /// The user cancelled the prompt of the speaker `id`: it stays off until
    /// the user turns it on, or, for a member, its pair or group does (S520).
    fn cancel_prompt(&mut self, id: String, problem: AirPlayProblem) {
        let owner = self
            .audio
            .airplay_holding_target(&id)
            .map_or_else(|| id.clone(), |target| target.id);
        if problem == AirPlayProblem::NeedsPin {
            self.audio.cancel_airplay_pairing(&id);
        } else {
            self.audio.cancel_airplay_password(&id);
        }
        if !self.audio.enabled_airplay().contains(&owner) {
            let by_hand = self.airplay_on_by_hand.remove(&owner);
            if pairing_rules::stays_refused(OffReason::Cancelled, by_hand) {
                self.airplay_refused.insert(owner, problem);
            }
        }
        self.stop_if_idle();
        self.take_events();
    }

    /// Stops streaming when a speaker was switched off and none is left on
    /// (S118, S162).
    fn stop_if_idle(&mut self) {
        if self.is_idle() {
            self.log
                .log(|| "session stops: no speaker is on".to_owned());
            self.audio.stop();
            self.clear_switch_notices();
        }
    }

    /// A stop clears the switch notice, which says the old source still plays (S141).
    fn stop_streaming(&mut self) {
        self.audio.stop();
        self.clear_switch_notices();
    }

    /// Logs the master's move once it has rested for [`MASTER_LOG_SETTLE`].
    fn settle_master_log(&mut self, now: Instant) {
        let Some(pending) = self
            .master_move
            .take_if(|pending| now.duration_since(pending.at) >= MASTER_LOG_SETTLE)
        else {
            return;
        };
        self.log
            .log(|| master_volume_line(pending.from, pending.to, pending.by));
    }

    /// Both switch notices describe a stream that a stop has ended.
    fn clear_switch_notices(&mut self) {
        self.clear_if(NoticeSubject::Source, |message| {
            matches!(
                message,
                NoticeMessage::SwitchFailed { .. } | NoticeMessage::SourceSwitched { .. }
            )
        });
    }

    /// Picking the source or pair already in use answers its notice while
    /// streaming; while stopped the notice says why streaming stopped (S163).
    /// While streaming a capture notice means another app still holds the
    /// input (S333), which no pick answers, and the not-connected notice
    /// means the device is still unplugged (S329).
    fn clear_source_notice_if_running(&mut self) {
        if self.running() && !self.audio.waits_for_input() {
            self.clear_if(NoticeSubject::Source, |message| {
                !matches!(message, NoticeMessage::CaptureFailed)
            });
        }
    }

    /// Starts streaming when a speaker was switched on while nothing streams
    /// (S119, S162).
    fn start_if_switched_on(&mut self) {
        let action = self.streaming_after(SpeakerEvent::SwitchedOn);
        if action == StreamingAction::Start {
            self.start_session(StartOrigin::User);
        }
        self.note_speakers();
    }

    /// Marks the running session as having had a speaker once one plays in
    /// it, so it stops when the last one goes (S162). One switched on that
    /// fails to start doesn't count.
    fn note_speakers(&mut self) {
        if self.had_speaker || !self.running() {
            return;
        }
        self.had_speaker = self
            .audio
            .outputs()
            .iter()
            .any(|output| output.enabled && output.playing)
            || self
                .audio
                .airplay_speakers()
                .iter()
                .any(|speaker| speaker.enabled && speaker.playing)
            || self
                .audio
                .cast_speakers()
                .iter()
                .any(|speaker| speaker.enabled && speaker.status == CastStatus::Playing);
    }

    /// Streaming runs, a speaker has played in it, and none is on now (S118,
    /// S162).
    fn is_idle(&self) -> bool {
        self.streaming_after(SpeakerEvent::SwitchedOff) == StreamingAction::Stop
    }

    /// Takes in what the audio backend reports. Returns whether it reported
    /// anything.
    fn take_events(&mut self) -> bool {
        let events = self.audio.poll();
        let any = !events.is_empty();
        for event in events {
            self.handle(event);
        }
        self.forget_stale_waits();
        self.save_local_volumes() || any
    }

    /// Saves at once the levels the outputs were found at or left at, so
    /// a crash before the next poll still puts them back (S472). Returns
    /// whether the notices changed.
    fn save_local_volumes(&mut self) -> bool {
        // A failing file is retried by the poll alone, so its wait counts once a poll.
        self.unsaved.is_none()
            && self.audio.local_volumes() != self.saved.local_volumes
            && self.persist()
    }

    /// Only a speaker that is on while streaming is on waits: turned off, or
    /// streaming stopped, its next start is a new attempt that hasn't waited
    /// yet.
    fn forget_stale_waits(&mut self) {
        let running = self.running();
        if std::mem::replace(&mut self.streamed, running) && !running {
            self.end_hand_marks();
        }
        if !running {
            self.busy.clear();
            self.forget_waits(|_| false);
            self.forget_lost(&[]);
            return;
        }
        let outputs = self.audio.enabled_outputs();
        self.busy.retain(|id| outputs.contains(id));
        self.forget_lost(&outputs);
        let airplay = self.audio.enabled_airplay();
        self.forget_waits(|id| airplay.contains(id));
    }

    /// Drops the disconnected notice of every output not in `on` (S68).
    fn forget_lost(&mut self, on: &[String]) {
        let stale: Vec<NoticeSubject> = self
            .notices
            .iter()
            .filter(|(subject, posted)| {
                matches!(posted.message, NoticeMessage::SpeakerLost { .. })
                    && !matches!(subject, NoticeSubject::Speaker(SpeakerKey::Local(id)) if on.contains(id))
            })
            .map(|(subject, _)| subject.clone())
            .collect();
        self.notices.clear(&stale);
    }

    /// Drops the AirPlay waits `keep` turns down, with their notices: nothing
    /// retries or starts those speakers any more.
    fn forget_waits(&mut self, keep: impl Fn(&String) -> bool) {
        let stale: Vec<String> = self
            .reconnecting
            .keys()
            .filter(|id| !keep(id))
            .cloned()
            .collect();
        for id in stale {
            self.reconnecting.remove(&id);
            self.end_reconnect_notice(&id, NoticeEnd::LeftSender);
        }
    }

    /// The stream ended, and with it the PIN session each click bought
    /// (S223). A speaker whose pairing or prompt is still open, shown or
    /// queued, keeps its mark, as the backend keeps it, so the pairing turns
    /// it on.
    fn end_hand_marks(&mut self) {
        let waiting = self.audio.airplay_waiting_for_user();
        self.airplay_on_by_hand.retain(|id| waiting.contains(id));
    }

    fn handle(&mut self, event: BackendEvent) {
        match event {
            BackendEvent::OutputsChanged => {
                self.outputs_known = true;
                self.migrate_delays_if_due();
                self.outputs_listed();
            }
            // It stays on, and plays again once its device is back. A device
            // still listed only lost its stream (after a format change, say):
            // the next poll opens it again, so that needs no notice.
            BackendEvent::OutputLost { id } => {
                if !self.audio.outputs().iter().any(|output| output.id == id) {
                    let speaker = self.output_name(&id);
                    self.post(speaker_subject(&id), NoticeMessage::SpeakerLost { speaker });
                }
            }
            // Its stream stalled twice in a row while its device stays
            // listed (S326), or its listed device refused to open for 30 s
            // (S331): it stays on and is opened again, and the notice clears
            // once a stream plays.
            BackendEvent::OutputStalled { id } | BackendEvent::OutputRefused { id } => {
                let speaker = self.output_name(&id);
                self.post(speaker_subject(&id), NoticeMessage::SpeakerLost { speaker });
            }
            // It ran away twice within 30 s (S347) and plays on.
            BackendEvent::OutputStruggling { id } => {
                let speaker = self.output_name(&id);
                self.post(
                    speaker_subject(&id),
                    NoticeMessage::SpeakerStruggling { speaker },
                );
            }
            BackendEvent::OutputPlaysAgain { id } => {
                self.clear_if(speaker_subject(&id), |message| {
                    matches!(
                        message,
                        NoticeMessage::SpeakerLost { .. } | NoticeMessage::SpeakerStruggling { .. }
                    )
                });
            }
            BackendEvent::OutputFailed { id, .. } => {
                self.busy.remove(&id);
                self.output_failed(&id, false);
            }
            // It stays on, and plays once the other app lets go of its
            // device; the notice then clears itself, and its row waits
            // meanwhile.
            BackendEvent::OutputBusy { id } => {
                self.busy.insert(id.clone());
                let speaker = self.output_name(&id);
                self.post(speaker_subject(&id), NoticeMessage::SpeakerBusy { speaker });
            }
            BackendEvent::OutputFree { id } => {
                self.busy.remove(&id);
                self.clear_if(speaker_subject(&id), |message| {
                    matches!(message, NoticeMessage::SpeakerBusy { .. })
                });
            }
            // Streaming stays on while another app holds the input (S333).
            // The existing capture notice stands in until the maintainer
            // approves a busy-specific text.
            BackendEvent::CaptureBusy => {
                self.post(NoticeSubject::Source, NoticeMessage::CaptureFailed);
            }
            BackendEvent::InputAway => {
                let source = self.chosen_name();
                self.post(
                    NoticeSubject::Source,
                    NoticeMessage::InputNotConnected { source },
                );
            }
            BackendEvent::InputMoved { from, to, name } => {
                if let Chosen::Input { endpoint_id, .. } = &self.chosen
                    && *endpoint_id == from
                {
                    self.chosen = Chosen::Input {
                        endpoint_id: to.clone(),
                        name,
                    };
                }
                if let Some(pair) = self.input_pairs.remove(&from) {
                    self.audio.set_input_pair(&from, 0);
                    self.audio.set_input_pair(&to, pair);
                    self.input_pairs.insert(to, pair);
                }
            }
            BackendEvent::CaptureFree => {
                self.clear_if(NoticeSubject::Source, |message| {
                    matches!(
                        message,
                        NoticeMessage::CaptureFailed | NoticeMessage::InputNotConnected { .. }
                    )
                });
            }
            BackendEvent::Stopped { reason } => {
                let message = match reason {
                    StopReason::SourceQuit => {
                        // A dismissed double-audio notice was about this run
                        // of the app.
                        self.heard_twice_dismissed.remove(&self.chosen.key());
                        NoticeMessage::SourceQuit {
                            source: self.quit_notice_name(),
                        }
                    }
                    StopReason::CaptureFailed(BackendError::InputGone) => {
                        NoticeMessage::InputDisconnected {
                            source: self.chosen_name(),
                        }
                    }
                    StopReason::CaptureFailed(BackendError::MicrophoneBlocked) => {
                        NoticeMessage::MicrophoneBlocked {
                            source: self.chosen_name(),
                        }
                    }
                    StopReason::CaptureFailed(_) => NoticeMessage::CaptureLost,
                    // The whole system is the source even so (S227).
                    StopReason::SystemSwitchFailed(_) => {
                        let source = self.quit_notice_name();
                        self.heard_twice_dismissed.remove(&self.chosen.key());
                        self.keep_mix();
                        self.chosen = Chosen::WholeSystem;
                        NoticeMessage::SourceSwitched {
                            source,
                            started: false,
                        }
                    }
                };
                self.post(NoticeSubject::Source, message);
                self.refresh_sources();
            }
            // The quit app's choice gives way to the whole system, as a
            // source the user picked would (S141, S227).
            BackendEvent::SwitchedToSystem => {
                let source = self.quit_notice_name();
                self.heard_twice_dismissed.remove(&self.chosen.key());
                self.keep_mix();
                self.chosen = Chosen::WholeSystem;
                self.notices.clear(&[NoticeSubject::Capture]);
                self.post(
                    NoticeSubject::Source,
                    NoticeMessage::SourceSwitched {
                        source,
                        started: true,
                    },
                );
                self.refresh_sources();
            }
            BackendEvent::SwitchFailed { error } => {
                self.switch_failed(&error);
                self.refresh_sources();
            }
            BackendEvent::HeardTwice { paths } => self.heard_twice_changed(paths),
            BackendEvent::WaitingForAudio { waiting: true } => {
                let app = match &self.chosen {
                    Chosen::App { name, .. } => Some(name.clone()),
                    _ => None,
                };
                self.post(
                    NoticeSubject::Capture,
                    NoticeMessage::WaitingForAudio { app },
                );
            }
            BackendEvent::WaitingForAudio { waiting: false } => {
                self.clear_if(NoticeSubject::Capture, |message| {
                    matches!(message, NoticeMessage::WaitingForAudio { .. })
                });
            }
            BackendEvent::Woke => {
                let shown = self.airplay_none_found();
                let cast_shown = self.cast_list();
                self.airplay_quiet_polls = 0;
                self.cast_quiet_polls = 0;
                if shown {
                    self.log.log(|| {
                        "AirPlay: the PC woke; the no-receiver note goes for another 20 s"
                            .to_owned()
                    });
                }
                let cast_shows = self.cast_list();
                if cast_shows != cast_shown {
                    self.log
                        .log(|| format!("Cast: the speaker list's note is now {cast_shows:?}"));
                }
            }
            BackendEvent::AirPlayChanged => self.airplay_listed(),
            BackendEvent::CastChanged => {
                let mut names = std::mem::take(&mut self.cast_names);
                let speakers = self.audio.cast_speakers();
                for speaker in &speakers {
                    if speaker.product != ProductKind::Unknown {
                        self.products.insert(cast_key(&speaker.id), speaker.product);
                    }
                }
                let listed: BTreeMap<String, String> = speakers
                    .into_iter()
                    .map(|speaker| (speaker.id.clone(), self.cast_own_name(&speaker)))
                    .collect();
                names.retain(|id, _| self.key_kept(&cast_key(id)));
                names.extend(listed);
                self.cast_names = names;
                // Safe on every list change: idle only once a speaker played and none is on.
                self.stop_if_idle();
            }
            BackendEvent::CastIdentified { from, to } => self.cast_identified(&from, &to),
            BackendEvent::CastPlaying { id } => {
                // The warning of C131 comes just before playing and shows once.
                self.clear_if(NoticeSubject::Cast(id), |message| !plays_anyway(message));
                self.note_speakers();
            }
            BackendEvent::CastFailed { id, problem } => self.cast_cant_play(&id, problem),
            BackendEvent::CastSenderFailed { was_on } => {
                // Its speakers left the list, so what was said about them no longer holds.
                let about_cast: Vec<NoticeSubject> = self
                    .notices
                    .iter()
                    .filter(|(subject, _)| matches!(subject, NoticeSubject::Cast(_)))
                    .map(|(subject, _)| subject.clone())
                    .collect();
                self.notices.clear(&about_cast);
                if let Some(id) = was_on {
                    let speaker = self.cast_name(&id);
                    self.post(
                        NoticeSubject::CastSender,
                        NoticeMessage::CastSenderStopped { speaker },
                    );
                }
                self.stop_if_idle();
            }
            BackendEvent::CastUnauthenticated { id } => {
                let speaker = self.cast_name(&id);
                let problem = ui_model::CastProblem::Unauthenticated;
                let message = NoticeMessage::CastCantPlay { speaker, problem };
                self.post(NoticeSubject::Cast(id), message);
            }
            BackendEvent::CastMemoryChanged => {
                self.save_cast_memory();
            }
            BackendEvent::SpeakersTaken { ids } => {
                let new: Vec<String> = ids.difference(&self.taken).cloned().collect();
                for id in new {
                    self.reconnecting.remove(&id);
                    self.end_reconnect_notice(&id, NoticeEnd::LeftSender);
                }
                self.taken = ids;
            }
            BackendEvent::AirPlayWaitOver { id } => {
                self.reconnecting.remove(&id);
                self.end_reconnect_notice(&id, NoticeEnd::WaitOver);
            }
            BackendEvent::AirPlayPlaying { id } => {
                self.note_speakers();
                self.reconnecting.remove(&id);
                self.ptp_off.remove(&id);
                self.ptp_played = true;
                self.ptp_rows_changed();
                self.end_reconnect_notice(&id, NoticeEnd::Plays);
            }
            BackendEvent::AirPlayUnannounced { id, unannounced } => {
                if unannounced {
                    // Not a failure: the user has nothing to do (P215).
                    self.reconnecting.insert(id.clone(), Waiting::NotOnNetwork);
                    self.end_reconnect_notice(&id, NoticeEnd::LeftNetwork);
                } else if self.reconnecting.get(&id) == Some(&Waiting::NotOnNetwork) {
                    self.reconnecting.remove(&id);
                }
            }
            BackendEvent::AirPlayTrouble { id, problem } => {
                let waiting = match problem {
                    AirPlayProblem::TooManyAirPlay2Speakers => Waiting::ForAirPlay2Slot,
                    AirPlayProblem::PtpOtherNetwork => Waiting::ForPtp,
                    _ => Waiting::Reconnecting,
                };
                self.reconnecting.insert(id.clone(), waiting);
                let speaker = self.airplay_name(&id);
                self.post(
                    airplay_subject(&id),
                    NoticeMessage::AirPlayRetrying {
                        speaker,
                        problem: ui_problem(problem),
                    },
                );
            }
            BackendEvent::AirPlayFailed { id, problem } => {
                self.reconnecting.remove(&id);
                // It is off, so the click that turned it on is spent (S223).
                let by_hand = self.airplay_on_by_hand.remove(&id);
                let reason = match problem {
                    AirPlayProblem::NotAccepted => OffReason::NotAccepted,
                    AirPlayProblem::PairingNotYet => OffReason::PairingNotYet,
                    AirPlayProblem::StillNeedsCode => OffReason::StillNeedsCode,
                    AirPlayProblem::NeedsPin => OffReason::NeedsPin,
                    // Its password still held, it turned its stored pairing
                    // down (S223).
                    AirPlayProblem::NeedsPassword
                        if self
                            .audio
                            .airplay_speakers()
                            .iter()
                            .any(|speaker| speaker.id == id && speaker.holds_password) =>
                    {
                        OffReason::PairingNotYet
                    }
                    _ => OffReason::Other,
                };
                if pairing_rules::stays_refused(reason, by_hand) {
                    self.airplay_refused.insert(id.clone(), problem);
                }
                let timing = problem == AirPlayProblem::TimingUnavailable;
                if timing {
                    self.ptp_off.insert(id.clone());
                } else {
                    self.ptp_off.remove(&id);
                    self.ptp_rows_changed();
                }
                let raises = timing
                    && ptp_notice_raised(
                        self.ptp_taken.is_some(),
                        self.ptp_taken
                            .as_mut()
                            .is_some_and(|raised| raised.insert(id.clone())),
                    );
                self.airplay_cant_play(&id, problem);
                if raises {
                    self.post(
                        NoticeSubject::AirPlayPtp,
                        NoticeMessage::AirPlayPtpPortsTaken,
                    );
                }
            }
            BackendEvent::AirPlayMemberNeedsPassword { id, member_id } => {
                self.reconnecting.remove(&id);
                // Its other member would play for a moment at every try.
                self.airplay_refused
                    .insert(id.clone(), AirPlayProblem::NeedsPassword);
                let system = self.audio.airplay_listed_name(&member_id);
                let message = NoticeMessage::AirPlayMemberNeedsPassword {
                    target: self.airplay_name(&id),
                    member: self.custom_names.shown(
                        &airplay_key(&member_id),
                        &system.unwrap_or_else(|| shown_text(&member_id)),
                    ),
                };
                self.airplay_off(&id, AirPlayProblem::NeedsPassword, message);
            }
            BackendEvent::AirPlayPaired { id } => {
                self.reconnecting.remove(&id);
                self.log
                    .log(|| format!("{} is paired and on", self.airplay_name(&id)));
                self.notices.clear(&[airplay_subject(&id)]);
                self.start_if_switched_on();
            }
            // Its Retry starts a new sender (`retry_airplay`).
            BackendEvent::AirPlayStopped => {
                self.forget_waits(|_| false);
                // Retry starts a new stream, though capture runs on.
                self.end_hand_marks();
                self.post(NoticeSubject::AirPlay, NoticeMessage::AirPlayStopped);
            }
            BackendEvent::AirPlayPtpFree => {
                self.ptp_taken = None;
                self.notices.clear(&[NoticeSubject::AirPlayPtp]);
            }
            // The sender tells it again only after the ports were bound in
            // between, so each report starts a new episode.
            BackendEvent::AirPlayPtpPortsTaken => {
                self.ptp_taken = Some(BTreeSet::new());
                self.ptp_played = false;
                self.post(
                    NoticeSubject::AirPlayPtp,
                    NoticeMessage::AirPlayPtpPortsTaken,
                );
            }
            BackendEvent::MasterChanged => self.show_master_notice(),
            // The next snapshot shows it; no notice, no focus change (S198).
            BackendEvent::DeviceVolumeChanged { .. } | BackendEvent::HeldOutChanged => {}
            // Told once while the writes keep failing (the backend reports
            // only the changes); a write that works clears it.
            BackendEvent::PairingStore { saved: false } => {
                self.post(NoticeSubject::PairingsFile, NoticeMessage::PairingsNotSaved);
            }
            BackendEvent::PairingStore { saved: true } => {
                self.notices.clear(&[NoticeSubject::PairingsFile]);
            }
            // The pairings in it were missing since launch: told once, with
            // where the old file is.
            BackendEvent::PairingsKeptAside { file } => {
                self.post(
                    NoticeSubject::PairingsKeptAside,
                    NoticeMessage::PairingsKeptAside { file },
                );
            }
        }
    }

    /// The one-time notice about the master, while there is one (S507).
    fn show_master_notice(&mut self) {
        let number = |level: f64| level.round() as i32;
        let message = match self.audio.master_view().notice {
            None => {
                self.notices.clear(&[NoticeSubject::Master]);
                return;
            }
            Some(MasterNotice::LowerNumber { before, now }) => NoticeMessage::MasterLowerNumber {
                before: number(before),
                now: number(now),
            },
            Some(MasterNotice::Muted) => NoticeMessage::MasterStartsMuted,
            Some(MasterNotice::Zero) => NoticeMessage::MasterStartsAtZero,
        };
        if self.notices.get(&NoticeSubject::Master).is_none() {
            self.post(NoticeSubject::Master, message);
        }
    }

    /// Takes in where the source is heard straight now: see the module
    /// documentation.
    fn heard_twice_changed(&mut self, paths: Vec<DirectPath>) {
        let subject = HeardTwiceSubject {
            source: self.chosen.key(),
            endpoints: paths
                .iter()
                .map(|path| (path.endpoint_id.clone(), path.endpoint_name.clone()))
                .collect(),
        };
        let dismissed = !paths.is_empty()
            && self
                .heard_twice_dismissed
                .get(&subject.source)
                .is_some_and(|dismissed| {
                    paths
                        .iter()
                        .all(|path| dismissed.contains(&path.endpoint_id))
                });
        if paths.is_empty() || dismissed {
            self.heard_twice = None;
            if self.notices.clear(&[NoticeSubject::DoubleAudio]) {
                self.log.log(|| {
                    "notice about DoubleAudio cleared: the source is heard only through \
                     AudioSync"
                        .to_owned()
                });
            }
            if self.silent_output.installed() && !dismissed {
                self.silent_output.forget_installed();
            }
            if dismissed {
                self.log.log(|| {
                    format!(
                        "no notice about DoubleAudio: the user dismissed it for {:?}",
                        subject.endpoints
                    )
                });
            }
            return;
        }
        let shown = |path: &DirectPath| {
            self.custom_names
                .shown(&speaker_key(&path.endpoint_id), &path.endpoint_name)
        };
        let names = |plays_here: bool| -> Vec<String> {
            paths
                .iter()
                .filter(|path| path.audiosync_plays_here == plays_here)
                .map(shown)
                .collect()
        };
        let message = NoticeMessage::HeardTwice {
            source: self.chosen.notice_name(),
            mute: names(false),
            shared: names(true),
            default_output: paths
                .iter()
                .find(|path| path.reason == DirectReason::DefaultEndpoint)
                .map(shown),
            silent_output: self.silent_output_shown(),
        };
        let showing = self.heard_twice.as_ref() == Some(&subject)
            && self.notices.get(&NoticeSubject::DoubleAudio).is_some();
        if !showing {
            self.post(NoticeSubject::DoubleAudio, message);
        } else if let Some(posted) = self.notices.get_mut(&NoticeSubject::DoubleAudio)
            && posted.message != message
        {
            // The same outputs: only which of them AudioSync plays to
            // changed, so the notice changes where it is.
            self.log
                .log(|| format!("notice about DoubleAudio changed: {message:?}"));
            posted.message = message;
        }
        self.heard_twice = Some(subject);
    }

    /// Remembers that the user dismissed the double-audio notice showing.
    fn remember_heard_twice_dismissal(&mut self) {
        let Some(subject) = self.heard_twice.take() else {
            return;
        };
        self.log.log(|| {
            format!(
                "notice about DoubleAudio dismissed: it stays away for {} and {:?}",
                subject.source, subject.endpoints
            )
        });
        self.heard_twice_dismissed
            .entry(subject.source)
            .or_default()
            .extend(subject.endpoints.into_iter().map(|(id, _)| id));
    }

    /// The sources as the UI lists them: what is listed, and the chosen app
    /// among them while it isn't running, so the choice still shows.
    fn source_rows(&self) -> Vec<Source> {
        let mut rows: Vec<Source> = self
            .sources
            .iter()
            .filter(|source| !source.hands_free)
            .map(|source| Source {
                id: source_key(source),
                name: source.name.clone(),
                kind: match source.id {
                    SourceId::WholeSystem => SourceKind::System,
                    SourceId::App { .. } | SourceId::Apps { .. } => SourceKind::App,
                    SourceId::AppsExcept { .. } => SourceKind::AppsExcept,
                    SourceId::Input { .. } => SourceKind::Input,
                },
                channels: source.channels,
                apps: Vec::new(),
                unplugged: false,
            })
            .collect();
        // A mix goes first under the apps, right after System, as on the Mac (S344).
        let first_app = |rows: &[Source]| {
            rows.iter()
                .position(|row| row.kind != SourceKind::System)
                .unwrap_or(rows.len())
        };
        let chosen = self.chosen.key();
        if !rows.iter().any(|row| row.id == chosen) {
            let kind = match self.chosen {
                Chosen::Input { .. } => SourceKind::Input,
                Chosen::Mix {
                    mode: MixMode::AllExcept,
                    ..
                } => SourceKind::AppsExcept,
                _ => SourceKind::App,
            };
            // The UI lists a mix's apps in its own words.
            let (name, apps) = match &self.chosen {
                Chosen::Mix { apps, .. } => (String::new(), mix_names(apps)),
                chosen => (chosen.shown_name(), Vec::new()),
            };
            // Apps come before input devices, as in the listing; a chosen app
            // goes among the apps by name, as the listing sorts them.
            let by_name = matches!(self.chosen, Chosen::App { .. }).then(|| name.to_lowercase());
            let at = match kind {
                SourceKind::Input => rows.len(),
                _ if matches!(self.chosen, Chosen::Mix { .. }) => first_app(&rows),
                _ => rows
                    .iter()
                    .position(|row| {
                        row.kind == SourceKind::Input
                            || by_name.as_ref().is_some_and(|name| {
                                row.kind == SourceKind::App && row.name.to_lowercase() > *name
                            })
                    })
                    .unwrap_or(rows.len()),
            };
            // A chosen hands-free input shows under its name, last, as on the Mac (S355).
            let listed = self
                .sources
                .iter()
                .any(|source| source_key(source) == chosen);
            rows.insert(
                at,
                Source {
                    id: chosen,
                    name,
                    kind,
                    channels: 0,
                    apps,
                    unplugged: kind == SourceKind::Input && !listed,
                },
            );
        }
        if let Some(mix @ Chosen::Mix { mode, apps }) = self.kept_mix()
            && !rows.iter().any(|row| row.id == mix.key())
        {
            rows.insert(
                first_app(&rows),
                Source {
                    id: mix.key(),
                    name: String::new(),
                    kind: match mode {
                        MixMode::Only => SourceKind::App,
                        MixMode::AllExcept => SourceKind::AppsExcept,
                    },
                    channels: 0,
                    apps: mix_names(apps),
                    unplugged: false,
                },
            );
        }
        rows
    }

    /// An AirPlay speaker's row. `prompted`: the speaker whose pairing has
    /// the PIN prompt; another one pairing meanwhile waits for it.
    fn airplay_speaker(&self, speaker: AirPlayInfo, prompted: Option<&str>) -> Speaker {
        let waiting = prompted.is_some_and(|prompted| prompted != speaker.id);
        let id = airplay_key(&speaker.id);
        let in_target = self
            .audio
            .airplay_holding_target(&speaker.id)
            .map(|target| InTarget {
                id: airplay_key(&target.id),
                name: self
                    .custom_names
                    .shown(&airplay_key(&target.id), &target.name),
            });
        Speaker {
            auto_connect: self.auto_connect.contains(&id),
            name: self.custom_names.shown(&id, &speaker.name),
            system_name: speaker.name,
            id,
            kind: if speaker.airplay2 {
                SpeakerKind::AirPlay2
            } else {
                SpeakerKind::AirPlay
            },
            enabled: speaker.enabled,
            // The speaker's own 0 to 100 level, as its display shows it (S290).
            volume: row_level(speaker.device_level),
            delay_ms: None,
            availability: if speaker.pairing && waiting {
                Availability::WaitingToPair
            } else if speaker.pairing {
                Availability::Pairing
            } else {
                availability(speaker.availability)
            },
            paired: speaker.paired,
            holds_password: speaker.holds_password,
            holds_credentials: speaker.holds_credentials,
            code_every_time: speaker.code_every_time,
            standby: speaker.standby_hint,
            refused_for_code: self.airplay_refused.contains_key(&speaker.id),
            own_volume: Some(speaker.volume),
            // An AirPlay speaker's volume is its own slider (S192).
            device_volume: None,
            system_volume: None,
            waiting: self
                .audio
                .airplay_waiting_for_user()
                .contains(&speaker.id)
                .then_some(if speaker.pairing {
                    Waiting::ForPin
                } else {
                    Waiting::ForPassword
                })
                .or_else(|| self.taken.contains(&speaker.id).then_some(Waiting::Taken))
                .or_else(|| self.reconnecting.get(&speaker.id).copied())
                .filter(|_| speaker.enabled),
            cast: None,
            // Members go by their given names, as a Cast group's do (S228).
            group: speaker.group.map(|mut group| {
                let named = group.members.iter_mut().zip(&group.member_ids);
                for (name, id) in named.chain(group.missing.iter_mut().zip(&group.missing_ids)) {
                    *name = self.custom_names.shown(&airplay_key(id), name);
                }
                group.members.sort_by_key(|name| name.to_lowercase());
                group.missing.sort_by_key(|name| name.to_lowercase());
                group
            }),
            product: speaker.product,
            mic_left_out: None,
            in_target,
        }
    }

    /// A pairing's PIN prompt as the UI shows it.
    fn pin_prompt(&self, prompt: AirPlayPinPrompt) -> PinPrompt {
        let speaker_id = airplay_key(&prompt.id);
        PinPrompt {
            name: self.custom_names.shown(&speaker_id, &prompt.name),
            speaker_id,
            phase: match prompt.phase {
                PairingPhase::Starting => PinPhase::Starting,
                PairingPhase::WaitingForPin => PinPhase::Ready,
                PairingPhase::Checking => PinPhase::Checking,
            },
            wrong_pin: prompt.wrong_pin,
        }
    }

    fn speaker(&self, output: OutputInfo) -> Speaker {
        let id = speaker_key(&output.id);
        let mic_left_out = left_out(&output);
        Speaker {
            auto_connect: self.auto_connect.contains(&id),
            name: self.custom_names.shown(&id, &output.name),
            system_name: output.name,
            id,
            kind: speaker_kind(output.kind),
            enabled: output.enabled,
            volume: output.volume,
            // The reference has no delay setting (spec S181).
            delay_ms: (!output.is_reference).then_some(output.delay_ms),
            availability: Availability::Open,
            product: ProductKind::Unknown,
            paired: false,
            holds_password: false,
            holds_credentials: false,
            code_every_time: false,
            standby: false,
            refused_for_code: false,
            // Read only while the output is on (S192).
            own_volume: None,
            // The reference is read while off too, but hints only while on;
            // never in the ears, where a low level is already loud.
            device_volume: output
                .device_volume
                .filter(|_| output.enabled && output.traits.mic_kind() != MicKind::Headphones)
                .and_then(|device_volume| device_volume.hint()),
            system_volume: output.device_volume,
            waiting: (output.enabled && self.busy.contains(&output.id))
                .then_some(Waiting::ForDevice),
            cast: None,
            group: None,
            mic_left_out,
            in_target: None,
        }
    }

    /// The AirPlay delay field's value: L = L_s + A, while an AirPlay sender
    /// runs (spec S178, S181).
    fn airplay_delay_ms(&self) -> Option<f64> {
        self.audio
            .airplay_sender_latency_ms()
            .map(|sender| native_airplay_latency_ms(sender, self.audio.airplay_adjustment()))
    }

    /// The one-time migration of a format 1 settings file's delays (spec
    /// S180), once an output list is in: the saved trims become offsets
    /// relative to the reference, the reference's trim becomes the AirPlay
    /// delay adjustment, and the file is saved in the new format.
    fn migrate_delays_if_due(&mut self) {
        if !self.delays_to_migrate {
            return;
        }
        self.delays_to_migrate = false;
        let reference = self
            .audio
            .outputs()
            .into_iter()
            .find(|output| output.is_reference);
        let mut migrated = self.saved.clone();
        settings::migrate_delays(&mut migrated, reference.as_ref().map(|r| r.id.as_str()));
        for (id, speaker) in &migrated.outputs {
            self.audio.set_output_delay(id, speaker.delay_ms);
        }
        self.audio
            .set_airplay_adjustment(migrated.airplay_adjustment_ms);
        self.log.log(|| {
            let relative_to = reference.as_ref().map_or_else(
                || "no reference output".to_owned(),
                |r| format!("{} ({})", r.name, r.id),
            );
            format!(
                "settings: {} output delay(s) migrated to offsets relative to {relative_to}; \
                 AirPlay delay adjustment {} ms",
                migrated.outputs.len(),
                migrated.airplay_adjustment_ms
            )
        });
        self.saved = migrated;
        self.must_save = true;
        self.persist();
    }

    /// Hands every zone member's zone volume to the backend (S249), by kind
    /// under the backend's own IDs, with the own volumes that change in the
    /// same step; a key this build can't parse plays nowhere and is left out.
    fn push_zone_volumes(&mut self, own: &[(SpeakerKey, f64)]) {
        let mut volumes = ZoneVolumes::default();
        for zone in self.zones.list() {
            volumes.names.push((zone.name.clone(), zone.volume));
            for member in &zone.members {
                let (map, id) = match SpeakerKey::parse(member) {
                    Some(SpeakerKey::Local(id)) => (&mut volumes.outputs, id),
                    Some(SpeakerKey::AirPlay(id)) => (&mut volumes.airplay, id),
                    Some(SpeakerKey::Cast(id)) => (&mut volumes.cast, id),
                    None => continue,
                };
                map.insert(id, zone.volume);
            }
        }
        self.audio.set_zone_volumes(volumes, own);
    }

    /// Sends the zone volumes after an edit of the zones. Each speaker that
    /// left or joined one since `before` gets the own volume that keeps the
    /// level heard, here and in the presets (S518).
    fn push_moved_speakers(&mut self, before: &Zones) {
        let mut own = Vec::new();
        for moved in self.zones.moved_since(before) {
            for preset in &mut self.presets {
                preset.zone_changed(&moved);
            }
            let Some(key) = SpeakerKey::parse(moved.key) else {
                continue;
            };
            let volume = |zone: Option<&Zone>| zone.map_or(NO_ZONE_POSITION, |zone| zone.volume);
            let (from, to) = (volume(moved.from), volume(moved.to));
            // Set again, an unchanged volume would end S503's first time on.
            if matches!(key, SpeakerKey::Local(_)) && from == to && to == NO_ZONE_POSITION {
                continue;
            }
            let heard = self.audio.level_heard(&key);
            let mut kept = heard.map(|level| own_joining(level, to));
            // What a speaker that isn't listed is saved with.
            if let SpeakerKey::AirPlay(id) = &key
                && let Some(saved) = self.saved.airplay.get_mut(id)
            {
                saved.volume =
                    kept.unwrap_or_else(|| own_joining(device_level(saved.volume, from), to));
                kept = Some(saved.volume);
            }
            own.extend(kept.map(|volume| (key, volume)));
        }
        self.push_zone_volumes(&own);
    }
}

/// Sets `from_phone` for one web remote command and clears it on drop, so
/// a panic midway can't leave the PC's own switches without an attempt.
struct PhoneCommand<'a, A: AudioBackend>(&'a mut AudioAdapter<A>);

impl<'a, A: AudioBackend> PhoneCommand<'a, A> {
    fn start(adapter: &'a mut AudioAdapter<A>) -> Self {
        adapter.from_phone = true;
        PhoneCommand(adapter)
    }
}

impl<A: AudioBackend> Drop for PhoneCommand<'_, A> {
    fn drop(&mut self) {
        self.0.from_phone = false;
    }
}

impl<A: AudioBackend> Backend for AudioAdapter<A> {
    fn snapshot(&self) -> AppState {
        let reference_name = self
            .audio
            .outputs()
            .into_iter()
            .find(|output| output.is_reference)
            .map(|output| {
                self.custom_names
                    .shown(&speaker_key(&output.id), &output.name)
            });
        let pin_prompt = self.audio.airplay_pin_prompt();
        let prompted = pin_prompt.as_ref().map(|prompt| prompt.id.as_str());
        let (speakers, hidden) = self.without_hidden(
            self.audio
                .outputs()
                .into_iter()
                .map(|output| self.speaker(output))
                .chain(
                    self.audio
                        .airplay_speakers()
                        .into_iter()
                        // A single receiver that can't play isn't listed, as on the Mac (S222).
                        .filter(|speaker| {
                            has_row(
                                speaker.group.is_some(),
                                matches!(
                                    speaker.availability,
                                    AirPlayAvailability::PairingNotYet
                                        | AirPlayAvailability::AirPlay2NotYet
                                        | AirPlayAvailability::Unsupported
                                ),
                            )
                        })
                        .map(|speaker| self.airplay_speaker(speaker, prompted)),
                )
                .chain(
                    self.audio
                        .cast_speakers()
                        .into_iter()
                        .map(|speaker| self.cast_speaker(speaker)),
                )
                .collect(),
        );
        let absent = self.absent_members(&speakers, &hidden);
        let mut state = AppState {
            reference_name,
            airplay_delay_ms: self.airplay_delay_ms(),
            airplay_extra_ms: self.audio.airplay_adjustment(),
            airplay_none_found: self.airplay_none_found(),
            airplay_searching: self.airplay_searching(),
            running: self.running(),
            no_speaker_on: self.running() && self.enabled_count() == 0,
            sources: self.source_rows(),
            source_id: self.chosen.key(),
            input_pair: self.chosen_input_pair(),
            mix_apps: self.mix_apps(),
            mix_all_except: mix_mode(&self.chosen, self.mix_mode) == MixMode::AllExcept,
            master_volume: self.audio.master_volume(),
            master: self.audio.master_view(),
            master_unmute: self.master_unmute,
            speakers,
            absent,
            hidden,
            zones: self.zones.list().to_vec(),
            equalizer: self.equalizer,
            equalizer_curves: self.equalizer_curves.clone(),
            presets: Vec::new(),
            current_preset: None,
            picked_preset: self.picked_preset.clone(),
            notices: self
                .notices
                .iter()
                .map(|(subject, posted)| Notice {
                    id: posted.id,
                    subject: format!("{subject:?}"),
                    message: posted.message.clone(),
                    time: posted.time.clone(),
                    post: 0,
                })
                .collect(),
            pin_prompt: pin_prompt.map(|prompt| self.pin_prompt(prompt)),
            password_prompt: self.audio.airplay_password_prompt().map(|prompt| {
                let speaker_id = airplay_key(&prompt.id);
                PasswordPrompt {
                    name: self.custom_names.shown(&speaker_id, &prompt.name),
                    speaker_id,
                    wrong: prompt.wrong,
                }
            }),
            when_source_quits: self.when_source_quits,
            resume_after_sleep: self.resume_after_sleep,
            release_when_quiet: self.release_when_quiet,
            release_minutes: self.release_minutes,
            cast_list: self.cast_list(),
            cast_by_address: self.audio.cast_discovery() != CastDiscovery::Off,
            cast_on: self.audio.cast_on(),
            calibration: CalibrationState {
                speaker_id: self.calibration.id.as_deref().map(speaker_key),
                phase: self.calibration.phase,
                busy: self.calibration_run.is_some() || self.calibrate_all.run.is_some(),
                own_run_holds: self.calibration_run.is_some(),
            },
            calibrate_all: self.calibrate_all_state(),
        };
        ui_model::show_presets(&mut state, &self.presets, &self.presets_leaving_reference);
        state
    }

    fn set_running(&mut self, on: bool) {
        self.set_running_by(on, PowerControl::Switch);
    }

    fn set_running_by(&mut self, on: bool, by: PowerControl) {
        self.log.log(|| match (on, by) {
            (true, _) => "the user switched streaming on".to_owned(),
            (false, PowerControl::Switch) => {
                "session stops: the power switch turned streaming off".to_owned()
            }
            (false, PowerControl::TrayMenu) => {
                "session stops: the tray menu turned streaming off".to_owned()
            }
        });
        if !on {
            if self.running() {
                self.gate.user_switched_off();
                self.audio.stop();
            }
            self.clear_switch_notices();
            self.forget_stale_waits();
            let _ = self.save_local_volumes();
            return;
        }
        let action = self.streaming_after(SpeakerEvent::StartRequested);
        match action {
            // With no speaker on too: the first one switched on joins.
            StreamingAction::Start => {
                self.audio.pick_cast();
                self.start_session(StartOrigin::User);
            }
            StreamingAction::Stop => self.audio.stop(),
            StreamingAction::Nothing => {}
        }
    }

    /// A new source clears the old one's notices; while streaming, capture
    /// starts again from it (S141, S163).
    fn select_source(&mut self, id: &str) {
        let Some(picked) = self
            .sources
            .iter()
            .find(|source| source_key(source) == id)
            .map(Chosen::from_source)
            .or_else(|| self.kept_mix().filter(|mix| mix.key() == id).cloned())
        else {
            return;
        };
        self.pick(picked);
    }

    fn toggle_mix_app(&mut self, executable: &str) {
        let Some(app) = self
            .mix_apps()
            .into_iter()
            .find(|app| app.id.eq_ignore_ascii_case(executable))
        else {
            return;
        };
        let mode = mix_mode(&self.chosen, self.mix_mode);
        let picked = mix_toggle(
            &self.chosen,
            mode,
            SavedMixApp {
                executable: app.id,
                name: app.name,
            },
        );
        self.pick(picked);
    }

    fn select_mix(&mut self, executables: &[String]) {
        let listed = self.mix_apps();
        let apps: Vec<SavedMixApp> = executables
            .iter()
            .filter_map(|id| listed.iter().find(|app| app.id.eq_ignore_ascii_case(id)))
            .map(|app| SavedMixApp {
                executable: app.id.clone(),
                name: app.name.clone(),
            })
            .collect();
        if apps.is_empty() {
            return;
        }
        let picked = mix_choice(MixMode::Only, apps);
        // The same apps in another order are the source in use (S344).
        let picked = if same_apps(&picked, &self.chosen) {
            self.chosen.clone()
        } else {
            picked
        };
        self.pick(picked);
    }

    fn set_mix_all_except(&mut self, on: bool) {
        let mode = if on {
            MixMode::AllExcept
        } else {
            MixMode::Only
        };
        let current = mix_mode(&self.chosen, self.mix_mode);
        self.mix_mode = mode;
        if mode != current {
            // The checked apps carry over to the other mode.
            let picked = mix_choice(mode, mix_checked(&self.chosen, current));
            self.pick(picked);
        }
    }

    /// A new pair is kept for the chosen input device; while streaming,
    /// capture starts again from it, as a new source does.
    fn select_input_pair(&mut self, pair: u16) {
        let Chosen::Input { endpoint_id, name } = &self.chosen else {
            return;
        };
        if self.chosen_input_pair() == pair {
            self.clear_source_notice_if_running();
            return;
        }
        let (endpoint_id, name) = (endpoint_id.clone(), name.clone());
        if pair == 0
            && InputPair::resolve(self.chosen_input_pair(), self.listed_channels(&endpoint_id)).1
        {
            // 1-2 already plays for the saved pair the device lacks (S14).
            self.input_pairs.remove(&endpoint_id);
            self.audio.set_input_pair(&endpoint_id, 0);
            self.clear_source_notice_if_running();
            return;
        }
        self.gate.source_picked();
        // A session waiting for its unplugged input opens on the new pair
        // once the device is listed again (S329).
        let waits = self.audio.waits_for_input();
        if !waits {
            self.note_switch_from();
        }
        self.log.log(|| {
            let channels = InputPair::offered(self.listed_channels(&endpoint_id))
                .get(usize::from(pair))
                .map_or_else(
                    || format!("pair {}", pair + 1),
                    |found| describe_pair(*found),
                );
            format!("input channels chosen for {name}: {channels}")
        });
        if pair == 0 {
            self.input_pairs.remove(&endpoint_id);
        } else {
            self.input_pairs.insert(endpoint_id.clone(), pair);
        }
        self.audio.set_input_pair(&endpoint_id, pair);
        if waits {
            return;
        }
        self.notices
            .clear(&[NoticeSubject::Source, NoticeSubject::Capture]);
        let switch = source_switch(self.running());
        let started = switch
            .start
            .is_some_and(|origin| self.start_session(origin));
        if switch.stop_keeping_airplay && !started && self.running() {
            self.audio.stop();
        }
    }

    fn set_master_volume(&mut self, position: f64) {
        self.audio.set_master_volume(position);
    }

    fn set_master_volume_by(&mut self, position: f64, by: MasterSource) {
        let from = self.audio.master_volume();
        self.audio.set_master_volume(position);
        let to = self.audio.master_volume();
        let from = self
            .master_move
            .as_ref()
            .map_or(from, |pending| pending.from);
        self.master_move = Some(MasterMove {
            from,
            to,
            by,
            at: Instant::now(),
        });
    }

    // Asked at every step of a slider, for which a whole snapshot would list every speaker.
    fn master_epoch(&self) -> u32 {
        self.audio.master_view().epoch
    }

    fn mute_master(&mut self, muted: bool) {
        self.log.log(|| {
            format!(
                "the user {} the computer at the master",
                if muted { "muted" } else { "unmuted" }
            )
        });
        self.audio.mute_master(muted);
        self.take_events();
    }

    fn follow_volumes(&mut self) -> bool {
        self.audio.follow_volumes();
        self.take_events()
    }

    fn keep_master_unmute(&mut self, level: f64) {
        self.master_unmute = Some(level);
    }

    fn set_speaker_enabled(&mut self, id: &str, on: bool) {
        self.unwatch(id);
        let endpoint_id = match SpeakerKey::parse(id) {
            Some(SpeakerKey::Local(endpoint_id)) => endpoint_id,
            Some(SpeakerKey::AirPlay(airplay_id)) => {
                self.set_airplay_enabled(&airplay_id, on);
                return;
            }
            Some(SpeakerKey::Cast(cast_id)) => {
                self.set_cast_enabled(&cast_id, on);
                return;
            }
            None => return,
        };
        self.log.log(|| {
            let state = if on { "on" } else { "off" };
            format!(
                "the user switched {} {state}",
                self.output_name(&endpoint_id)
            )
        });
        if on {
            // A new attempt.
            self.notices.clear(&[speaker_subject(&endpoint_id)]);
        }
        let result = self.audio.set_output_enabled(&endpoint_id, on);
        if result.is_err() {
            self.output_failed(&endpoint_id, true);
        }
        if on {
            self.start_if_switched_on();
        } else {
            self.stop_if_idle();
        }
        self.take_events();
    }

    /// Each switch as the member's own would make it, streaming started or
    /// stopped once at the end (S162): a Cast member going off for another
    /// would otherwise end the session the next one starts again.
    fn only_this_speaker(&mut self, id: &str) {
        let state = self.snapshot();
        let steps = state.only_this_steps(id);
        let turns_on = steps.iter().any(|(step, on)| step == id && *on);
        // Another app took it: the others would go off for nothing, and its
        // notice already says why.
        if turns_on
            && matches!(SpeakerKey::parse(id), Some(SpeakerKey::Cast(cast_id))
                if self.cast_taken_over(&cast_id))
        {
            self.log
                .log(|| format!("only {id}: another app has it, nothing switches"));
            return;
        }
        if steps.is_empty() {
            return;
        }
        self.log.log(|| {
            let name = state
                .speaker(id)
                .map_or(id, |speaker| speaker.name.as_str());
            format!("the user chose only {name} in its zone")
        });
        for (step, on) in &steps {
            let Some(key) = SpeakerKey::parse(step) else {
                continue;
            };
            self.unwatch(step);
            self.switch_zone_member(&key, *on);
        }
        if turns_on {
            self.start_if_switched_on();
        }
        self.stop_if_idle();
        self.take_events();
    }

    fn set_speaker_volume(&mut self, id: &str, position: f64) {
        match SpeakerKey::parse(id) {
            Some(SpeakerKey::Local(endpoint_id)) => {
                self.audio.set_output_volume(&endpoint_id, position);
            }
            Some(SpeakerKey::AirPlay(airplay_id)) => {
                self.audio.move_airplay_row(&airplay_id, position);
            }
            Some(SpeakerKey::Cast(cast_id)) => self.audio.move_cast_row(&cast_id, position),
            None => {}
        }
    }

    fn set_speaker_volume_editing(&mut self, id: &str, on: bool) {
        if let Some(SpeakerKey::AirPlay(airplay_id)) = SpeakerKey::parse(id) {
            self.audio.set_airplay_volume_dragging(&airplay_id, on);
        }
    }

    fn hold_speaker_volume_for_phone(&mut self, id: &str) {
        if let Some(SpeakerKey::AirPlay(airplay_id)) = SpeakerKey::parse(id) {
            self.audio.hold_airplay_volume_for_phone(&airplay_id);
        }
    }

    fn play_pause_pressed(&mut self, app: &str, playing: bool) {
        self.audio.airplay_play_pause_pressed(app, playing);
    }

    /// A local output's delay or a Cast speaker's measured offset (never
    /// negative); an AirPlay speaker has no delay of its own (spec S180).
    fn set_speaker_delay(&mut self, id: &str, ms: f64) {
        let Some(ms) = sanitize_offset_ms(ms).map(f64::round) else {
            return;
        };
        match SpeakerKey::parse(id) {
            Some(SpeakerKey::Local(endpoint_id)) => {
                // A step at the range's end sets the offset it already has,
                // which mustn't take the calibration's line away.
                let changed = !self
                    .audio
                    .outputs()
                    .iter()
                    .any(|output| output.id == endpoint_id && output.delay_ms == ms);
                self.audio.set_output_delay(&endpoint_id, ms);
                if changed {
                    self.calibration = self.calibration.offset_changed(&endpoint_id);
                }
            }
            Some(SpeakerKey::Cast(cast_id)) => {
                self.audio.set_cast_offset(&cast_id, ms.max(0.0));
            }
            Some(SpeakerKey::AirPlay(_)) | None => {}
        }
    }

    fn set_speaker_muted(&mut self, id: &str, muted: bool) {
        if let Some(cast_id) = cast_id(id) {
            self.log.log(|| {
                let state = if muted { "muted" } else { "unmuted" };
                format!("the user {state} {}", self.cast_name(cast_id))
            });
            self.audio.set_cast_muted(cast_id, muted);
        }
    }

    fn resync_speaker(&mut self, id: &str) {
        if let Some(cast_id) = cast_id(id) {
            self.audio.resync_cast(cast_id);
        }
    }

    fn check_cast_address(&mut self, text: &str) -> Result<CastAddressCheck, CastAddressError> {
        let Some(address) = CastAddress::parse(text) else {
            self.log
                .log(|| "Cast: Add by Address turned down what was typed".to_owned());
            return Err(CastAddressError::Invalid);
        };
        if self.audio.cast_discovery() == CastDiscovery::Off {
            self.log
                .log(|| "Cast: Add by Address found no Cast host to add to".to_owned());
            return Err(CastAddressError::NotFound);
        }
        Ok(CastAddressCheck {
            address,
            answers: self.cast_probe,
        })
    }

    fn add_checked_cast_address(
        &mut self,
        address: CastAddress,
        answered: bool,
    ) -> Result<(), CastAddressError> {
        if !answered {
            self.log
                .log(|| format!("Cast: nothing answers at {}", address.text()));
            return Err(CastAddressError::NotFound);
        }
        cast_address::add(&mut self.cast_addresses, &address);
        self.audio.add_cast_address(address.clone());
        self.take_events();
        let from = address.device_id().to_string();
        if let Some(listed) = self.audio.cast_speakers().into_iter().find(|speaker| {
            speaker.address.as_deref() == Some(address.text().as_str()) && speaker.id != from
        }) {
            self.cast_identified(&from, &listed.id);
        }
        Ok(())
    }

    fn remove_cast_address(&mut self, id: &str) {
        let Some(text) = cast_id(id).and_then(|cast_id| {
            self.audio
                .cast_speakers()
                .into_iter()
                .find(|speaker| speaker.id == cast_id)?
                .address
        }) else {
            return;
        };
        let Some(address) = CastAddress::parse(&text) else {
            return;
        };
        cast_address::remove(&mut self.cast_addresses, &address);
        self.cast_found_ids.remove(&address.text());
        self.audio.remove_cast_address(&address);
        self.take_events();
        if let Some(cast_id) = cast_id(id) {
            self.notices
                .clear(&[NoticeSubject::Cast(cast_id.to_owned())]);
        }
        // Hidden rows are left out of the snapshot, so ask the sender.
        let listed = self
            .audio
            .cast_speakers()
            .into_iter()
            .any(|speaker| Some(speaker.id.as_str()) == cast_id(id));
        if !listed {
            self.remove_from_zone(id);
        }
        self.stop_if_idle();
    }

    /// Stores the extra delay A the user entered (spec S178, S181).
    fn set_airplay_delay(&mut self, ms: f64) {
        if let Some(adjustment) = sanitize_airplay_adjustment_ms(ms) {
            self.audio.set_airplay_adjustment(adjustment);
        }
    }

    fn rename_speaker(&mut self, id: &str, name: &str) {
        let system = match SpeakerKey::parse(id) {
            Some(SpeakerKey::Local(endpoint_id)) => self.names.get(&endpoint_id).cloned(),
            Some(SpeakerKey::AirPlay(airplay_id)) => self.airplay_names.get(&airplay_id).cloned(),
            Some(SpeakerKey::Cast(cast_id)) => self.cast_system_name(&cast_id),
            None => None,
        };
        // A speaker never listed has no system name to come back to.
        let Some(system) = system else {
            return;
        };
        if self.custom_names.rename(id, name, &system) {
            let shown = self.custom_names.shown(id, &system);
            self.log
                .log(|| format!("speaker {id} ({system}) is shown as {shown}"));
        }
    }

    fn hide_speaker(&mut self, id: &str, kind: &str) {
        let state = self.snapshot();
        let Some(speaker) = state.speaker(id) else {
            return;
        };
        let reference = self
            .audio
            .outputs()
            .into_iter()
            .any(|output| output.is_reference && speaker_key(&output.id) == id);
        if reference {
            return;
        }
        let was_on = speaker.enabled;
        let name = speaker.name.clone();
        let asks_pin = state
            .pin_prompt
            .as_ref()
            .is_some_and(|prompt| prompt.speaker_id == id);
        if asks_pin {
            self.cancel_pairing(id);
        }
        let asks_password = state
            .password_prompt
            .as_ref()
            .is_some_and(|prompt| prompt.speaker_id == id);
        if asks_password {
            self.cancel_password(id);
        }
        // Hidden, not cancelled: nothing keeps it off once shown again (S520).
        if (asks_pin || asks_password)
            && let Some(SpeakerKey::AirPlay(airplay_id)) = SpeakerKey::parse(id)
        {
            self.airplay_refused.remove(&airplay_id);
        }
        if self
            .snapshot()
            .speaker(id)
            .is_some_and(|speaker| speaker.enabled)
        {
            self.set_speaker_enabled(id, false);
        }
        // One saved as on must not turn on once listed (C112).
        if let Some(SpeakerKey::Cast(cast_id)) = SpeakerKey::parse(id) {
            let _ = self.audio.set_cast_enabled(&cast_id, false);
        }
        // Its row is gone, and so is what it said.
        let subject = match SpeakerKey::parse(id) {
            Some(SpeakerKey::Local(endpoint_id)) => Some(speaker_subject(&endpoint_id)),
            Some(SpeakerKey::AirPlay(airplay_id)) => Some(airplay_subject(&airplay_id)),
            Some(SpeakerKey::Cast(cast_id)) => Some(NoticeSubject::Cast(cast_id)),
            None => None,
        };
        if let Some(subject) = subject {
            self.notices.clear(&[subject]);
        }
        self.hidden.push(SavedHidden {
            key: id.to_owned(),
            name,
            kind: kind.to_owned(),
        });
        self.log.log(|| {
            let state = if was_on { "on" } else { "off" };
            format!("speaker {id} hidden; it was {state}")
        });
    }

    fn unhide_speaker(&mut self, id: &str) {
        let before = self.hidden.len();
        self.hidden.retain(|entry| entry.key != id);
        if self.hidden.len() < before {
            self.log.log(|| format!("speaker {id} shown again"));
        }
    }

    fn set_auto_connect(&mut self, id: &str, on: bool) {
        self.log.log(|| {
            let state = if on { "on" } else { "off" };
            format!("auto-connect {state} for {id}")
        });
        if on {
            self.auto_connect.insert(id.to_owned());
        } else {
            self.auto_connect.remove(id);
        }
    }

    fn toggle_zone(&mut self, id: &str) {
        self.toggle_zone_keeping_off(id, &[]);
    }

    fn toggle_zone_from_phone(&mut self, id: &str, keep_off: &[String]) {
        let phone = PhoneCommand::start(self);
        phone.0.toggle_zone_keeping_off(id, keep_off);
    }

    fn recall_preset_from_phone(&mut self, id: &str, keep_off: &[String]) {
        let phone = PhoneCommand::start(self);
        let _ = phone.0.recall_preset_keeping_off(id, keep_off);
    }

    fn set_speaker_enabled_from_phone(&mut self, id: &str, on: bool) {
        let phone = PhoneCommand::start(self);
        phone.0.set_speaker_enabled(id, on);
    }

    fn new_zone(&mut self, name: &str) -> Result<(), ZoneError> {
        let members = self.snapshot().on_in_order();
        if members.is_empty() {
            return Err(ZoneError::NoActiveSpeakers);
        }
        let name = self.add_zone(name, &members);
        self.log
            .log(|| format!("zone \"{name}\" made of {} speaker(s)", members.len()));
        Ok(())
    }

    fn new_zone_with(&mut self, speaker_id: &str, name: &str) {
        let name = self.add_zone(name, &[speaker_id.to_owned()]);
        self.log
            .log(|| format!("zone \"{name}\" made of {speaker_id}"));
    }

    fn rename_zone(&mut self, id: &str, name: &str) {
        self.zones
            .rename(id, &crate::speaker_names::normalized(name));
    }

    fn delete_zone(&mut self, id: &str) {
        let before = self.zones.clone();
        if self.zones.delete(id) {
            self.log.log(|| format!("zone {id} deleted"));
            // A run ends on the zone going (S240) before the card lets go of it (S255).
            self.stop_calibrate_all_for_zones(false);
            self.calibrate_all
                .zone
                .take_if(|measured| measured.id == id);
            self.push_moved_speakers(&before);
            for preset in &mut self.presets {
                preset.zones.retain(|zone| zone.id != id);
            }
        }
    }

    fn move_to_zone(&mut self, speaker_id: &str, zone_id: &str) {
        let before = self.zones.clone();
        if self.zones.move_speaker(speaker_id, zone_id) {
            self.log
                .log(|| format!("{speaker_id} moved to zone {zone_id}"));
            self.push_moved_speakers(&before);
        }
    }

    fn remove_from_zone(&mut self, speaker_id: &str) {
        let before = self.zones.clone();
        if self.zones.remove_speaker(speaker_id) {
            self.log.log(|| format!("{speaker_id} left its zone"));
            self.push_moved_speakers(&before);
        }
    }

    fn set_zone_volume(&mut self, id: &str, volume: f64) {
        if self.zones.set_volume(id, volume) {
            self.push_zone_volumes(&[]);
        }
    }

    fn use_target_instead(&mut self, speaker_id: &str) {
        let state = self.snapshot();
        let Some(target) = state.member_target(speaker_id) else {
            return;
        };
        self.log
            .log(|| format!("zone: {} takes the place of {speaker_id}", target.id));
        let before = self.zones.clone();
        // Asks the sender, not the snapshot, so a hidden member leaves too.
        ui_model::use_target_instead(&mut self.zones, speaker_id, &target.id, |key| {
            matches!(SpeakerKey::parse(key), Some(SpeakerKey::AirPlay(id))
                if self.audio.airplay_holding_target(&id)
                    .is_some_and(|held| airplay_key(&held.id) == target.id))
        });
        self.push_moved_speakers(&before);
    }

    fn set_equalizer(&mut self, settings: EqSettings) {
        self.equalizer = settings.quantized();
        self.audio.set_equalizer(self.equalizer);
    }

    fn set_equalizer_curves(&mut self, curves: Vec<UserCurve>) {
        self.equalizer_curves = sanitized_curves(curves);
    }

    fn save_preset(&mut self, name: &str) -> Result<(), PresetError> {
        if self.presets.len() >= ui_model::MAX_PRESETS {
            return Err(PresetError::Full);
        }
        let ids = self.presets.iter().map(|preset| preset.id.as_str());
        let n = ui_model::next_id("preset:", ids, self.last_preset_id);
        let name = settings::cut(name.to_owned());
        let preset = self.capture_preset(&format!("preset:{n}"), &name)?;
        self.last_preset_id = n;
        self.picked_preset = Some(preset.id.clone());
        self.log.log(|| {
            format!(
                "preset \"{}\" saved with {} speaker(s)",
                preset.name,
                preset.members.len()
            )
        });
        self.presets.push(preset);
        Ok(())
    }

    fn rename_preset(&mut self, id: &str, name: &str) {
        let Some(preset) = self.presets.iter_mut().find(|preset| preset.id == id) else {
            return;
        };
        preset.name = settings::cut(presets::renamed_preset(&preset.name, name));
        let name = preset.name.clone();
        // The notice names the preset, so it follows the new name in place.
        if self
            .preset_notice
            .as_ref()
            .is_some_and(|cause| cause.id == id)
            && let Some(posted) = self.notices.get_mut(&NoticeSubject::Presets)
            && let NoticeMessage::PresetLeftOff { preset, .. } = &mut posted.message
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
        self.presets_leaving_reference.remove(id);
        self.picked_preset = Some(id.to_owned());
        self.log.log(|| format!("preset \"{name}\" updated"));
        Ok(())
    }

    fn delete_preset(&mut self, id: &str) {
        self.presets.retain(|preset| preset.id != id);
        if self.picked_preset.as_deref() == Some(id) {
            self.picked_preset = None;
        }
        self.log.log(|| format!("preset {id} deleted"));
        if self
            .preset_notice
            .as_ref()
            .is_some_and(|cause| cause.id == id)
        {
            self.clear_preset_notice();
        }
    }

    fn recall_preset(&mut self, id: &str) {
        let _ = AudioAdapter::recall_preset(self, id);
    }

    fn dismiss_notice(&mut self, id: u64) {
        let subject = self
            .notices
            .iter()
            .find(|(_, posted)| posted.id == id)
            .map(|(subject, _)| subject.clone());
        if let Some(subject) = subject {
            if subject == NoticeSubject::DoubleAudio {
                self.remember_heard_twice_dismissal();
            }
            if subject == NoticeSubject::Master {
                self.audio.dismiss_master_notice();
            }
            self.notices.clear(&[subject]);
        }
    }

    #[cfg(test)]
    fn dismiss_all_notices(&mut self) {
        if self.notices.get(&NoticeSubject::DoubleAudio).is_some() {
            self.remember_heard_twice_dismissal();
        }
        self.audio.dismiss_master_notice();
        self.notices.clear_all();
    }

    fn refresh_devices(&mut self) {
        self.log
            .log(|| "the user asked to list the devices again".to_owned());
        self.list_devices();
        // After a Wi-Fi switch only a fresh browse finds the speakers there (S352).
        self.audio.browse_again();
        self.airplay_quiet_polls = 0;
        // A sender that stopped by itself starts again only through its
        // notice's Retry, which may have been dismissed.
        if !self.audio.airplay_browsing() {
            self.log
                .log(|| "AirPlay is stopped: Refresh Devices starts it again".to_owned());
            let shown = self.notices.get(&NoticeSubject::AirPlay).is_some();
            self.start_airplay_again();
            if !shown {
                self.clear_if(NoticeSubject::AirPlay, |message| {
                    matches!(message, NoticeMessage::AirPlayStopped)
                });
            }
        }
    }

    /// Only a local output has a device volume to fix; the audio backend
    /// logs what it wrote (S201), and the row changes once Windows reports
    /// the change.
    fn fix_device_volume(&mut self, id: &str) {
        let Some(SpeakerKey::Local(endpoint_id)) = SpeakerKey::parse(id) else {
            return;
        };
        self.audio.fix_device_volume(&endpoint_id);
        self.take_events();
    }

    fn set_system_volume(&mut self, id: &str, level: f64) -> bool {
        let Some(SpeakerKey::Local(endpoint_id)) = SpeakerKey::parse(id) else {
            return false;
        };
        let taken = self.audio.set_device_volume(&endpoint_id, level);
        self.take_events();
        taken
    }

    fn add_silent_output(&mut self) {
        let missing = self.audio.silent_output_missing();
        if self.silent_output.start(missing) {
            self.audio.silent_output_installing(true);
            self.log
                .log(|| "the user asked to add the silent output (VB-CABLE)".to_owned());
            self.show_silent_output();
        }
    }

    /// The speakers that were on come back as they do after a launch: the
    /// backend kept their settings, and the auto-connect ones switch on as
    /// the new sender lists them.
    fn retry_airplay(&mut self) {
        self.log
            .log(|| "the user asked to start AirPlay again (Retry)".to_owned());
        self.start_airplay_again();
    }

    /// The PIN itself is never logged.
    fn submit_pin(&mut self, id: &str, pin: &str) {
        let Some(SpeakerKey::AirPlay(airplay_id)) = SpeakerKey::parse(id) else {
            return;
        };
        let sent = self.audio.submit_airplay_pin(&airplay_id, pin);
        self.log.log(|| {
            let what = if sent { "sent" } else { "not taken" };
            format!(
                "the user typed the PIN for {}: {what}",
                self.airplay_name(&airplay_id)
            )
        });
    }

    fn cancel_pairing(&mut self, id: &str) {
        let Some(SpeakerKey::AirPlay(airplay_id)) = SpeakerKey::parse(id) else {
            return;
        };
        self.log.log(|| {
            format!(
                "the user cancelled the pairing with {}",
                self.airplay_name(&airplay_id)
            )
        });
        self.cancel_prompt(airplay_id, AirPlayProblem::NeedsPin);
    }

    /// The password itself is never logged.
    fn submit_password(&mut self, id: &str, password: &str) {
        let Some(SpeakerKey::AirPlay(airplay_id)) = SpeakerKey::parse(id) else {
            return;
        };
        let taken = self.audio.submit_airplay_password(&airplay_id, password);
        self.log.log(|| {
            let what = if taken { "taken" } else { "not taken" };
            format!(
                "the user typed the password for {}: {what}",
                self.airplay_name(&airplay_id)
            )
        });
        if taken {
            self.notices.clear(&[airplay_subject(&airplay_id)]);
            self.start_if_switched_on();
        }
        self.take_events();
    }

    fn cancel_password(&mut self, id: &str) {
        let Some(SpeakerKey::AirPlay(airplay_id)) = SpeakerKey::parse(id) else {
            return;
        };
        self.log.log(|| {
            format!(
                "the user cancelled the password prompt of {}",
                self.airplay_name(&airplay_id)
            )
        });
        self.cancel_prompt(airplay_id, AirPlayProblem::NeedsPassword);
    }

    fn forget_pairing(&mut self, id: &str) {
        let Some(SpeakerKey::AirPlay(airplay_id)) = SpeakerKey::parse(id) else {
            return;
        };
        self.log.log(|| {
            format!(
                "the user forgot the pairing with {}",
                self.airplay_name(&airplay_id)
            )
        });
        self.audio.forget_airplay_pairing(&airplay_id);
        self.notices.clear(&[airplay_subject(&airplay_id)]);
        self.stop_if_idle();
        self.take_events();
    }

    fn input_peak(&mut self) -> Option<f32> {
        self.audio.input_peak()
    }

    fn sound_peak(&mut self) -> Option<f32> {
        self.audio.sound_peak()
    }

    fn sound_bands(&mut self) -> Option<[f32; 3]> {
        self.audio.sound_bands()
    }

    fn follow_new_sessions(&mut self) {
        self.audio.follow_new_sessions();
    }

    fn stop_new_defaults_copy(&mut self) {
        self.audio.stop_new_defaults_copy();
    }

    fn follow_outputs(&mut self) -> bool {
        self.audio.follow_outputs()
    }

    /// Also writes the settings file when anything changed since the last
    /// poll, so a slider drag is saved about twice a second at most.
    fn poll(&mut self) -> bool {
        self.settle_master_log(Instant::now());
        self.note_speakers();
        let mut changed = self.take_events();
        changed |= self.check_sound_output();
        changed |= self.check_airplay_ahead();
        self.polls += 1;
        if self.polls >= SOURCE_POLLS {
            self.polls = 0;
            changed |= self.refresh_sources();
        }
        changed |= self.count_airplay_quiet();
        changed |= self.count_cast_quiet();
        changed |= self.keep_settings_aside(true);
        changed |= self.remember_zone_names();
        changed |= self.tick_calibration();
        changed |= self.follow_calibration_context();
        changed |= self.follow_calibrate_all(false);
        changed |= self.follow_preset_notice();
        changed |= self.follow_silent_output();
        if self.cast_saving.is_some() {
            let told = self.cast_unsaved;
            self.save_cast_memory();
            changed |= told != self.cast_unsaved;
        }
        changed |= self.persist();
        changed
    }

    fn start_calibration(&mut self, id: &str) {
        let Some(SpeakerKey::Local(endpoint_id)) = SpeakerKey::parse(id) else {
            return;
        };
        if self.calibration_run.is_some() || self.calibrate_all.run.is_some() {
            return;
        }
        let outputs = self.audio.outputs();
        let output = outputs.iter().find(|output| output.id == endpoint_id);
        if output.and_then(left_out).is_some() {
            return;
        }
        let started = CalibrationRun::start(
            &mut self.audio,
            &endpoint_id,
            clock::now_ns(),
            self.log.clone(),
        );
        match started {
            Ok(run) => {
                let phase = run.phase();
                self.calibration_run = Some(run);
                self.show_calibration(&endpoint_id, phase);
            }
            Err(failure) => {
                self.show_calibration(&endpoint_id, calibration::Phase::Failed(failure))
            }
        }
    }

    fn cancel_calibration(&mut self) {
        if let Some(run) = self.calibration_run.as_mut() {
            run.cancel(&mut self.audio, clock::now_ns());
        }
        let _ = self.tick_calibration();
    }

    fn start_calibrate_all(&mut self) {
        if self.calibration_run.is_some() || self.calibrate_all.run.is_some() {
            return;
        }
        // After a zone run the card's button runs that zone again (spec S255).
        let measured = self.calibrate_all.zone.as_ref().map(|zone| zone.id.clone());
        if let Some(id) = measured.filter(|id| self.zones.get(id).is_some()) {
            return self.start_calibrate_zone(&id);
        }
        // The first click lists the outputs that sit out, so one can be
        // included anyway first (AppDelegate+CalibrateAll.swift:37-45).
        if !self.calibrate_all.shown {
            self.calibrate_all.shown = true;
            if !self.calibrate_all_state().left_out.is_empty() {
                return;
            }
        }
        let started = AllRun::start(
            &mut self.audio,
            &self.calibrate_all.included,
            clock::now_ns(),
            self.log.clone(),
        );
        self.calibrate_all_started(started, None);
    }

    fn start_calibrate_zone(&mut self, id: &str) {
        if self.calibration_run.is_some() || self.calibrate_all.run.is_some() {
            return;
        }
        let Some(zone) = self.zones.get(id).cloned() else {
            return;
        };
        let measured = MeasuredZone {
            id: zone.id.clone(),
            members: zone.members.clone(),
        };
        // The first click lists the members that sit out, so one can be
        // included anyway first (CalibrateAllFlow.previewsLeftOut).
        let shown = self.calibrate_all.zone.as_ref().map(|zone| &zone.id);
        if !self.calibrate_all.shown || shown != Some(&zone.id) {
            self.close_calibrate_all();
            self.calibrate_all.shown = true;
            let state = self.calibrate_all_state();
            let mut left_out = state.left_out.iter();
            if left_out.any(|left| zone.members.contains(&speaker_key(&left.id))) {
                self.calibrate_all.zone = Some(measured);
                return;
            }
        }
        let scope = self.zone_scope(&zone);
        self.log.log(|| {
            format!(
                "Calibrate Zone \"{}\": present {:?}, off {:?}",
                zone.name,
                scope.present,
                scope.off.iter().map(Member::key).collect::<Vec<_>>()
            )
        });
        let started = AllRun::start_zone(
            &mut self.audio,
            &self.calibrate_all.included,
            &scope,
            clock::now_ns(),
            self.log.clone(),
        );
        self.calibrate_all_started(started, Some(measured));
    }

    fn cancel_calibrate_all(&mut self) {
        if let Some(run) = self.calibrate_all.run.as_mut() {
            run.cancel(&mut self.audio, clock::now_ns());
        }
        let _ = self.tick_calibrate_all();
    }

    fn measure_again(&mut self, row: usize) {
        if self.calibration_run.is_some() || self.calibrate_all.run.is_some() {
            return;
        }
        let name = self
            .calibrate_all
            .sheet
            .as_ref()
            .and_then(|kept| kept.members.get(row))
            .map(|member| self.member_name(member));
        let Some(kept) = self.calibrate_all.sheet.as_mut() else {
            return;
        };
        let started = AllRun::again(
            &mut self.audio,
            &kept.sheet,
            &kept.members,
            kept.rate,
            kept.microphone.as_ref(),
            row,
            clock::now_ns(),
            self.log.clone(),
        );
        match started {
            Ok(run) => {
                kept.again_ended = None;
                self.calibrate_all.phase = AllPhase::Idle;
                self.calibrate_all.run = Some(run);
            }
            Err(failure) => {
                self.calibrate_all.phase = match (failure, name) {
                    (Failure::NotPlaying(missing), Some(name)) => {
                        AllPhase::CannotMeasureAgain(name, missing)
                    }
                    (failure, Some(name)) => AllPhase::AgainFailed(name, failure),
                    (failure, None) => AllPhase::Failed(failure),
                };
                self.calibrate_all.endings += 1;
            }
        }
    }

    fn apply_calibrate_all(&mut self) {
        if self.follow_calibrate_all(true) {
            return;
        }
        if self.calibrate_all.run.is_some() {
            return;
        }
        let Some(kept) = self.calibrate_all.sheet.as_mut() else {
            return;
        };
        let applied = match kept.sheet.apply() {
            Ok(applied) => applied,
            Err(refusal) => {
                self.log
                    .log(|| format!("Calibrate All: Apply refused: {refusal:?}"));
                return;
            }
        };
        // An off row's L_s was read while it didn't play: convert with a measured row's.
        let members: Vec<Member> = kept
            .members
            .iter()
            .enumerate()
            .filter(|(row, _)| !kept.sheet.is_off(*row))
            .map(|(_, member)| member.clone())
            .collect();
        self.log
            .log(|| format!("Calibrate All applied: {:?}", applied.changes));
        let before = self.audio.airplay_adjustment();
        for change in &applied.changes {
            self.write_calibrated(&members, &change.target, Some(change.new_ms));
        }
        let airplay_adjustment = applied
            .changes
            .iter()
            .any(|change| change.target == Target::AirPlay)
            .then(|| (before, self.audio.airplay_adjustment()));
        if let Some(kept) = self.calibrate_all.sheet.as_mut() {
            kept.applied = Some(applied);
            kept.airplay_adjustment = airplay_adjustment;
        }
        self.calibrate_all.phase = AllPhase::Idle;
        self.calibrate_all.endings += 1;
    }

    fn undo_calibrate_all(&mut self) {
        if self.calibrate_all.run.is_some() {
            return;
        }
        let Some(kept) = self.calibrate_all.sheet.as_mut() else {
            return;
        };
        let Some(applied) = kept.applied.take() else {
            return;
        };
        kept.undone = true;
        let members = kept.members.clone();
        let airplay_adjustment = kept.airplay_adjustment.take();
        let previous = applied.undo.undo();
        self.log
            .log(|| format!("Calibrate All undone: {previous:?}"));
        for (target, value) in &previous {
            match (target, airplay_adjustment) {
                (Target::AirPlay, Some((before, _))) => self.audio.set_airplay_adjustment(before),
                _ => self.write_calibrated(&members, target, *value),
            }
        }
        self.calibrate_all.endings += 1;
    }

    fn include_in_calibration(&mut self, id: &str, included: bool) {
        if self.calibrate_all.run.is_some() {
            return;
        }
        let ids = &mut self.calibrate_all.included;
        if included {
            ids.insert(id.to_owned());
        } else {
            ids.remove(id);
        }
    }

    fn close_calibrate_all(&mut self) {
        if self.calibrate_all.run.is_none() {
            self.calibrate_all = CalibrateAll {
                endings: self.calibrate_all.endings,
                ..CalibrateAll::default()
            };
        }
    }

    fn tick_calibration(&mut self) -> bool {
        let all = self.tick_calibrate_all();
        let Some(run) = self.calibration_run.as_mut() else {
            return all;
        };
        let changed = run.tick(&mut self.audio, clock::now_ns());
        let chosen = run.chosen().to_owned();
        let phase = run.phase();
        if !run.holds_outputs() {
            self.calibration_run = None;
        }
        let before = self.calibration.clone();
        if before.phase != phase || before.id.as_deref() != Some(chosen.as_str()) {
            self.show_calibration(&chosen, phase);
        } else {
            self.calibration.holds_outputs = self.calibration_run.is_some();
        }
        all || changed || before != self.calibration
    }

    fn view_settings(&self) -> ViewSettings {
        self.view.clone()
    }

    fn take_view_restored(&mut self) -> bool {
        std::mem::take(&mut self.view_restored)
    }

    fn set_view_settings(&mut self, settings: ViewSettings) {
        self.view = settings;
    }

    fn save_settings(&mut self) -> bool {
        self.must_save |= self.unsaved.is_some();
        let _ = self.persist();
        // Before the backend drops and the Cast host shuts down, so the last
        // offset change is kept even when its event was never polled.
        let cast_saved = self.save_cast_memory();
        // A run that writes nothing (no file, delays to migrate, no auto-connect) keeps changes unsaved.
        cast_saved && self.settings_file.path().is_some() && self.current_settings() == self.saved
    }

    fn shut_down(&mut self) -> bool {
        let quit_by = Instant::now() + self.quit_wait;
        if self.running() {
            self.log.log(|| "session stops: AudioSync quits".to_owned());
        }
        // The sender ends with it, so what was saved for the speakers on stays.
        self.airplay_unrestored.extend(self.audio.enabled_airplay());
        self.audio.shut_down();
        // Windows may end the process now: the devices are back, and the next
        // launch reads a file from before that rightly (S472).
        self.quit_by = Some(quit_by);
        let _ = self.persist();
        // A save that failed is tried once more.
        self.save_settings()
    }

    fn restore_default_output(&mut self) {
        self.audio.restore_default_output();
    }

    #[cfg(test)]
    fn set_when_source_quits(&mut self, setting: WhenSourceQuits) {
        self.log.log(|| {
            format!(
                "when the source app quits: {} (was {})",
                setting.stored(),
                self.when_source_quits.stored()
            )
        });
        self.when_source_quits = setting;
        self.audio.set_when_source_quits(setting);
    }

    fn set_resume_after_sleep(&mut self, on: bool) {
        self.log
            .log(|| format!("resume playback after sleep: {on}"));
        self.resume_after_sleep = on;
        self.audio.set_resume_after_sleep(on);
    }

    fn set_release_when_quiet(&mut self, on: bool, minutes: u32) {
        let minutes = minutes.clamp(1, audiosync_core::policy::on_demand::MAX_RELEASE_MINUTES);
        self.log
            .log(|| format!("auto-disconnect AirPlay and Cast: {on}, after {minutes} min"));
        self.release_when_quiet = on;
        self.release_minutes = minutes;
        self.audio.set_release_when_quiet(on.then_some(minutes));
    }
}

/// The kind a local output shows as; "This PC" lists the built-in ones.
fn speaker_kind(kind: OutputKind) -> SpeakerKind {
    match kind {
        OutputKind::BuiltIn => SpeakerKind::BuiltIn,
        OutputKind::Headphones => SpeakerKind::Headphones,
        OutputKind::Bluetooth => SpeakerKind::Bluetooth,
        OutputKind::Usb => SpeakerKind::Usb,
        OutputKind::UsbHeadphones => SpeakerKind::UsbHeadphones,
        OutputKind::UsbSpeakers => SpeakerKind::UsbSpeakers,
        OutputKind::Hdmi => SpeakerKind::Hdmi,
        OutputKind::DisplayPort => SpeakerKind::DisplayPort,
        OutputKind::Virtual => SpeakerKind::Virtual,
        OutputKind::Other => SpeakerKind::Other,
    }
}

/// The kind microphone calibration leaves `output` out for, if any. The
/// reference is never left out: it is what the others are measured against.
fn left_out(output: &OutputInfo) -> Option<MicKind> {
    let kind = output.traits.mic_kind();
    (kind != MicKind::Speaker && !output.is_reference).then_some(kind)
}

/// The UI's ID of a local output.
fn speaker_key(endpoint_id: &str) -> String {
    SpeakerKey::Local(endpoint_id.to_owned()).to_string()
}

/// The UI's ID of an AirPlay speaker.
fn airplay_key(id: &str) -> String {
    SpeakerKey::AirPlay(id.to_owned()).to_string()
}

/// The UI's ID of a Google Cast speaker.
fn cast_key(id: &str) -> String {
    SpeakerKey::Cast(id.to_owned()).to_string()
}

/// Whether a click that switches `key` on starts it though it is on (S482).
fn yielded(state: &AppState, key: &SpeakerKey) -> bool {
    state
        .speaker(&key.to_string())
        .is_some_and(Speaker::yielded)
}

/// The device ID in a Cast speaker's UI ID; `None` for any other speaker.
fn cast_id(key: &str) -> Option<&str> {
    SpeakerKey::cast_id(key)
}

fn ui_cast_problem(problem: CastProblem) -> ui_model::CastProblem {
    use ui_model::CastProblem as P;
    match problem {
        CastProblem::Busy => P::Busy,
        CastProblem::NotResponding => P::NotResponding,
        CastProblem::Refused => P::Refused,
        CastProblem::Blocked => P::Blocked,
        CastProblem::TakenOver => P::TakenOver,
        CastProblem::ConnectionLost => P::ConnectionLost,
        CastProblem::SearchStopped => P::SearchStopped,
        CastProblem::NotGenuine => P::NotGenuine,
    }
}

/// Whether an AirPlay ID is a stereo pair's or home theater's, which plays
/// over AirPlay 2 only (spec S149, P176).
fn is_airplay_target(id: &str) -> bool {
    id.starts_with("pair:") || id.starts_with("theater:")
}

/// What a notice about one local output is about.
fn speaker_subject(endpoint_id: &str) -> NoticeSubject {
    NoticeSubject::Speaker(SpeakerKey::Local(endpoint_id.to_owned()))
}

/// What a notice about one AirPlay speaker is about.
fn airplay_subject(id: &str) -> NoticeSubject {
    NoticeSubject::Speaker(SpeakerKey::AirPlay(id.to_owned()))
}

/// Whether `message` warns that a Google Cast speaker didn't prove it's
/// genuine and plays anyway (C131).
fn plays_anyway(message: &NoticeMessage) -> bool {
    matches!(
        message,
        NoticeMessage::CastCantPlay {
            problem: ui_model::CastProblem::Unauthenticated,
            ..
        }
    )
}

fn sender_subject(notice: SenderNotice) -> NoticeSubject {
    match notice {
        SenderNotice::Stopped => NoticeSubject::AirPlay,
        SenderNotice::PtpPorts => NoticeSubject::AirPlayPtp,
    }
}

/// How an AirPlay speaker's row shows whether it can play.
fn availability(availability: AirPlayAvailability) -> Availability {
    match availability {
        AirPlayAvailability::Open => Availability::Open,
        AirPlayAvailability::NeedsPassword => Availability::NeedsCode,
        AirPlayAvailability::NeedsPin => Availability::NeedsCode,
        AirPlayAvailability::PairingNotYet => Availability::PairingNotYet,
        AirPlayAvailability::AirPlay2NotYet => Availability::AirPlay2NotYet,
        AirPlayAvailability::Unsupported => Availability::Unsupported,
    }
}

/// An AirPlay problem as a notice words it.
fn ui_problem(problem: AirPlayProblem) -> ui_model::AirPlayProblem {
    use ui_model::AirPlayProblem as P;
    match problem {
        AirPlayProblem::NotResponding => P::NotResponding,
        AirPlayProblem::ConnectionLost => P::ConnectionLost,
        AirPlayProblem::Busy => P::Busy,
        AirPlayProblem::Refused => P::Refused,
        AirPlayProblem::NeedsPassword => P::NeedsPassword,
        AirPlayProblem::NeedsPin => P::NeedsPin,
        AirPlayProblem::StillNeedsCode => P::StillNeedsCode,
        AirPlayProblem::NotAccepted => P::NotAccepted,
        AirPlayProblem::PairingFailed => P::PairingFailed,
        AirPlayProblem::CodeRefused => P::CodeRefused,
        AirPlayProblem::PairingNotYet => P::PairingNotYet,
        AirPlayProblem::AirPlay2NotYet => P::AirPlay2NotYet,
        AirPlayProblem::TimingUnavailable => P::TimingUnavailable,
        AirPlayProblem::TooManyAirPlay2Speakers => P::TooManyAirPlay2Speakers,
        AirPlayProblem::PtpOtherNetwork => P::PtpOtherNetwork,
        AirPlayProblem::PlaysThroughSpeakers => P::PlaysThroughSpeakers,
        AirPlayProblem::ReceiverUnverified => P::ReceiverUnverified,
        AirPlayProblem::AppleTvPlays => P::AppleTvPlays,
        AirPlayProblem::PlaysInGroup => P::PlaysInGroup,
        AirPlayProblem::Unsupported => P::Unsupported,
    }
}

/// A listed source as the debug log names it.
fn describe_source(source: &SourceInfo) -> String {
    match &source.id {
        SourceId::WholeSystem => source.name.clone(),
        SourceId::App { root_pid } => format!(
            "{} ({}, process {root_pid})",
            source.name, source.executable
        ),
        SourceId::Input { endpoint_id } => format!("{} (input device {endpoint_id})", source.name),
        SourceId::Apps { .. } | SourceId::AppsExcept { .. } => source.name.clone(),
    }
}

/// The UI's ID of a listed source.
fn source_key(source: &SourceInfo) -> String {
    match &source.id {
        SourceId::WholeSystem => SYSTEM_KEY.to_owned(),
        SourceId::App { root_pid } => app_key(*root_pid, &source.executable),
        SourceId::Input { endpoint_id } => input_key(endpoint_id),
        SourceId::Apps { .. } | SourceId::AppsExcept { .. } => format!("mix:{}", source.name),
    }
}

/// The UI's ID of an app source. Executable names can't hold a colon.
fn app_key(root_pid: u32, executable: &str) -> String {
    format!("app:{root_pid}:{executable}")
}

/// The UI's ID of an input device source.
fn input_key(endpoint_id: &str) -> String {
    format!("input:{endpoint_id}")
}

#[cfg(test)]
mod device_volume_tests;

/// The name a Cast speakers' file that didn't read is kept aside under,
/// with the time added (`cast-speakers.ignored-<time>.json`).
const CAST_IGNORED_FILE_NAME: &str = "cast-speakers.ignored.json";

/// Copies the Cast speakers' file at `path` aside when this run's Cast
/// memory didn't come from it: it was `unread_at_launch`, or it isn't a
/// JSON object ([`DeviceMemory::read_json`](audiosync_cast::host::DeviceMemory::read_json),
/// read as the launch reads it). An object whose entries are all damaged
/// reads as an empty memory and is not kept. Returns the copy's path,
/// `None` when there is no file or nothing to keep, and the file's text
/// when it reads now but didn't at launch. A file that can't be read is an
/// error, and must not be replaced.
fn keep_unread_cast_file_aside(
    path: &std::path::Path,
    unread_at_launch: bool,
) -> std::io::Result<(Option<PathBuf>, Option<String>)> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok((None, None)),
        Err(error) => return Err(error),
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let reads = audiosync_cast::host::DeviceMemory::read_json(&text).is_some();
    if reads && !unread_at_launch {
        return Ok((None, None));
    }
    let kept = data_folder::keep_bytes_aside(path, CAST_IGNORED_FILE_NAME, &bytes)?;
    Ok((Some(kept), reads.then_some(text)))
}

#[cfg(test)]
mod tests {
    use audiosync_core::policy::system_volume::position_db;
    use audiosync_core::volume::{DEFAULT_LOCAL_POSITION, output_gain, zoned_output_gain};

    use audiosync_airplay::discovery::Device;
    use audiosync_airplay::error::{ErrorKind, SessionError};
    use audiosync_airplay::pairing::PairingEvent;
    use audiosync_airplay::sender::{SenderEvent, SpeakerState as AirPlayState};
    use audiosync_cast::discovery::DEVICE_PORT;
    use audiosync_cast::error::{ConnectError, LaunchError};
    use audiosync_cast::group::GroupMember;
    use audiosync_cast::host::{AttemptId, DeviceMemory, HostEvent};
    use audiosync_cast::session::{SessionEnd, SessionError as CastSessionError, SessionEvent};

    use super::*;
    use crate::audio::airplay::StartedSender;
    use crate::audio::airplay::tests::{
        APPLE_TV_TXT, Call, FakeAirPlay, OPEN_TXT, airplay2_device, airplay2_every_time_tv,
        airplay2_flagged, airplay2_tv, device, dual_device, id_of,
    };
    use crate::audio::capture::{CaptureTarget, LoopbackMode};
    use crate::audio::cast::tests::{
        ATTIC as CAST_ATTIC, FakeCast, KITCHEN as CAST_KITCHEN, LIVING as CAST_LIVING,
        id as cast_device,
    };
    use crate::audio::mock::{MOCK_OWN_PID, MockBackend};
    use crate::audio::pairings::PairingStore;
    use crate::audio::pairings::tests::credentials;
    use crate::audio::routing::HOLD_CHECKS;
    use crate::audio::test_cells::SyncCell;
    use crate::data_folder::held::{HeldFile, hold};
    use crate::debug_log::{FILE_NAME, TEST_FLUSH, assert_in_order, read_messages, test_dir};
    use crate::ui_model::{
        CastMembers, CastProblem as UiCastProblem, MAX_DELAY_MS, MIN_DELAY_MS, SpeakerState,
    };

    const SPEAKERS: &str = "speakers";
    const HEADPHONES: &str = "headphones";
    const PLAYER_PID: u32 = 2000;

    /// Two outputs, both off, and one app, as at startup.
    fn adapter() -> AudioAdapter<MockBackend> {
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        audio.connect_output(HEADPHONES, "Headphones");
        audio.add_app(PLAYER_PID, "player.exe");
        AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default())
    }

    /// The UI's ID of output `endpoint_id`.
    fn key(endpoint_id: &str) -> String {
        format!("lc:{endpoint_id}")
    }

    fn player() -> String {
        format!("app:{PLAYER_PID}:player.exe")
    }

    fn turn_on(adapter: &mut AudioAdapter<MockBackend>, endpoint_id: &str) {
        adapter.set_speaker_enabled(&key(endpoint_id), true);
    }

    fn messages(adapter: &AudioAdapter<MockBackend>) -> Vec<NoticeMessage> {
        adapter
            .snapshot()
            .notices
            .into_iter()
            .map(|notice| notice.message)
            .collect()
    }

    fn enabled(adapter: &AudioAdapter<MockBackend>, endpoint_id: &str) -> bool {
        adapter
            .snapshot()
            .speaker(&key(endpoint_id))
            .is_some_and(|speaker| speaker.enabled)
    }

    fn playing(adapter: &AudioAdapter<MockBackend>) -> Vec<String> {
        adapter.audio.playing_ids()
    }

    fn captures(adapter: &AudioAdapter<MockBackend>) -> Vec<(LoopbackMode, u32)> {
        adapter
            .audio
            .driver()
            .captures_started()
            .iter()
            .flat_map(|target| match target {
                CaptureTarget::Loopback(activation) => vec![*activation],
                CaptureTarget::Mix(activations) => activations.clone(),
                CaptureTarget::Input { .. } => Vec::new(),
            })
            .map(|activation| (activation.mode, activation.target_pid))
            .collect()
    }

    /// The input devices captured, by endpoint ID, in order.
    fn input_captures(adapter: &AudioAdapter<MockBackend>) -> Vec<String> {
        adapter
            .audio
            .driver()
            .captures_started()
            .iter()
            .filter_map(|target| match target {
                CaptureTarget::Input { endpoint_id, .. } => Some(endpoint_id.clone()),
                CaptureTarget::Loopback(_) | CaptureTarget::Mix(_) => None,
            })
            .collect()
    }

    const MIC: &str = "{0.0.1.00000000}.{mic}";

    fn mic() -> String {
        format!("input:{MIC}")
    }

    fn mix_app(executable: &str) -> SavedMixApp {
        SavedMixApp {
            executable: executable.to_owned(),
            name: executable.trim_end_matches(".exe").to_owned(),
        }
    }

    // covers: S242, S353 (one app checked is a plain app source)
    #[test]
    fn checking_apps_builds_a_mix_and_unchecking_them_goes_back_to_one_app_or_the_system() {
        let player = Chosen::App {
            root_pid: 10,
            executable: "player.exe".to_owned(),
            name: "player".to_owned(),
        };
        let both = mix_toggle(&player, MixMode::Only, mix_app("browser.exe"));
        assert_eq!(
            both,
            Chosen::Mix {
                mode: MixMode::Only,
                apps: vec![mix_app("player.exe"), mix_app("browser.exe")],
            }
        );
        assert_eq!(both.key(), "mix:only:player.exe,browser.exe");
        assert_eq!(
            both.id(),
            SourceId::Apps {
                root_pids: Vec::new(),
                executables: vec!["player.exe".to_owned(), "browser.exe".to_owned()],
            },
            "the pids are found at the next listing"
        );
        let one = mix_toggle(&both, MixMode::Only, mix_app("PLAYER.EXE"));
        assert!(
            matches!(&one, Chosen::App { executable, root_pid: 0, .. } if executable == "browser.exe"),
            "one app left in \"only these\" is a plain app: {one:?}"
        );
        assert_eq!(
            mix_toggle(&one, MixMode::Only, mix_app("browser.exe")),
            Chosen::WholeSystem
        );
    }

    // covers: S242
    #[test]
    fn the_double_audio_notice_leaves_the_all_except_wording_to_the_ui() {
        let except = mix_choice(
            MixMode::AllExcept,
            vec![mix_app("game.exe"), mix_app("chat.exe")],
        );
        assert_eq!(
            except.notice_name(),
            Some(SourceName::AllAppsExcept(vec![
                "game".into(),
                "chat".into()
            ]))
        );
        let only = mix_choice(
            MixMode::Only,
            vec![mix_app("game.exe"), mix_app("chat.exe")],
        );
        assert_eq!(
            only.notice_name(),
            Some(SourceName::Apps(vec!["game".into(), "chat".into()]))
        );
        assert_eq!(Chosen::WholeSystem.notice_name(), None);
    }

    // covers: S242
    #[test]
    fn all_except_keeps_one_app_as_a_mix_and_switching_mode_carries_the_checked_apps() {
        let except = mix_toggle(
            &Chosen::WholeSystem,
            MixMode::AllExcept,
            mix_app("game.exe"),
        );
        assert_eq!(
            except,
            Chosen::Mix {
                mode: MixMode::AllExcept,
                apps: vec![mix_app("game.exe")],
            }
        );
        assert_eq!(
            except.id(),
            SourceId::AppsExcept {
                executables: vec!["game.exe".to_owned()]
            }
        );
        assert_eq!(mix_mode(&except, MixMode::Only), MixMode::AllExcept);
        assert_eq!(mix_checked(&except, MixMode::Only), Vec::new());
        let carried = mix_choice(MixMode::Only, mix_checked(&except, MixMode::AllExcept));
        assert!(matches!(carried, Chosen::App { ref executable, .. } if executable == "game.exe"));
        assert_eq!(
            mix_choice(
                MixMode::AllExcept,
                vec![mix_app("a.exe"), mix_app("A.EXE"), mix_app("")]
            ),
            Chosen::Mix {
                mode: MixMode::AllExcept,
                apps: vec![mix_app("a.exe")],
            },
            "repeats and empty names are dropped"
        );
    }

    // covers: S211 (the order: whole system, apps, inputs)
    #[test]
    fn input_devices_are_listed_after_the_apps_and_can_be_streamed() {
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Microphone (USB Audio)", "USB");
        adapter
            .audio
            .connect_input("hf", "Headset (Hands-Free)", "BTHHFENUM");
        adapter.refresh_sources();
        let state = adapter.snapshot();
        let sources: Vec<(&str, &str, SourceKind)> = state
            .sources
            .iter()
            .map(|s| (s.id.as_str(), s.name.as_str(), s.kind))
            .collect();
        assert_eq!(
            sources,
            [
                ("system", "All System Audio", SourceKind::System),
                ("app:2000:player.exe", "Player", SourceKind::App),
                (mic().as_str(), "Microphone (USB Audio)", SourceKind::Input),
            ]
        );
        turn_on(&mut adapter, SPEAKERS);
        adapter.select_source(&mic());
        adapter.set_running(true);
        assert!(adapter.snapshot().running);
        assert_eq!(input_captures(&adapter), [MIC]);
        assert_eq!(playing(&adapter), [SPEAKERS]);
    }

    // covers: S211 (a chosen app that isn't running keeps its place by name)
    #[test]
    fn a_chosen_app_that_quits_is_listed_by_name_among_the_apps() {
        let mut adapter = adapter();
        adapter.audio_mut().add_app(3000, "alpha.exe");
        adapter.audio_mut().add_app(4000, "zebra.exe");
        adapter
            .audio
            .connect_input(MIC, "Microphone (USB Audio)", "USB");
        adapter.refresh_sources();
        adapter.select_source(&player());
        adapter.audio_mut().quit_app(PLAYER_PID);
        adapter.refresh_sources();
        let state = adapter.snapshot();
        let names: Vec<&str> = state.sources.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "All System Audio",
                "Alpha",
                "Player",
                "Zebra",
                "Microphone (USB Audio)"
            ]
        );
    }

    // covers: S489
    #[test]
    fn the_unmute_level_is_saved_and_restored_and_a_file_without_it_keeps_none() {
        let mut adapter = adapter();
        adapter.restore(Settings {
            master_volume: 0.0,
            master_unmute: Some(27.0),
            ..Settings::default()
        });
        assert_eq!(adapter.snapshot().master_unmute, Some(27.0));
        adapter.keep_master_unmute(30.0);
        assert_eq!(adapter.current_settings().master_unmute, Some(30.0));
        let (read, _) =
            Settings::from_json(r#"{"version": 2, "master_volume": 0}"#).expect("it reads");
        assert_eq!(read.master_unmute, None);
    }

    // covers: S355
    #[test]
    fn an_input_device_choice_is_saved_and_restored_while_it_is_unplugged() {
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Microphone (USB Audio)", "USB");
        adapter.refresh_sources();
        adapter.select_source(&mic());
        let saved = adapter.current_settings();
        assert_eq!(saved.source, SavedSource::System);
        assert_eq!(
            saved.input_device,
            Some(SavedInput {
                id: MIC.to_owned(),
                name: "Microphone (USB Audio)".to_owned(),
            })
        );

        // At the next launch the device is unplugged: the choice stays, and
        // shows under its saved name, after the apps.
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        audio.add_app(PLAYER_PID, "player.exe");
        let mut restored = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        restored.restore(saved);
        restored.refresh_sources();
        let state = restored.snapshot();
        assert_eq!(state.source_id, mic());
        let last = state.sources.last().expect("listed");
        assert_eq!(
            (last.id.as_str(), last.name.as_str(), last.kind),
            (mic().as_str(), "Microphone (USB Audio)", SourceKind::Input)
        );

        // Streaming doesn't start without it, and says so.
        turn_on(&mut restored, SPEAKERS);
        restored.set_running(true);
        assert!(!restored.snapshot().running);
        assert_eq!(
            messages(&restored),
            [NoticeMessage::InputNotConnected {
                source: "Microphone (USB Audio)".to_owned()
            }]
        );
        assert!(input_captures(&restored).is_empty());

        // Plugged in again, it streams.
        restored
            .audio
            .connect_input(MIC, "Microphone (USB Audio)", "USB");
        restored.set_running(true);
        assert!(restored.snapshot().running);
        assert_eq!(input_captures(&restored), [MIC]);
    }

    // covers: S355 (a chosen hands-free input that is plugged in is listed and refused)
    #[test]
    fn a_chosen_hands_free_input_is_listed_last_by_name_and_refused() {
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        audio.connect_input(MIC, "Microphone (USB Audio)", "USB");
        audio.connect_input("hf", "Headset (Example Buds Hands-Free)", "BTHHFENUM");
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        let mut saved = adapter.current_settings();
        saved.input_device = Some(SavedInput {
            id: "hf".to_owned(),
            name: "Headset (Example Buds Hands-Free)".to_owned(),
        });
        adapter.restore(saved);
        adapter.refresh_sources();
        let state = adapter.snapshot();
        let inputs: Vec<(&str, bool)> = state
            .sources
            .iter()
            .filter(|s| s.kind == SourceKind::Input)
            .map(|s| (s.name.as_str(), s.unplugged))
            .collect();
        assert_eq!(
            inputs,
            [
                ("Microphone (USB Audio)", false),
                ("Headset (Example Buds Hands-Free)", false)
            ]
        );

        turn_on(&mut adapter, SPEAKERS);
        adapter.set_running(true);
        assert!(!adapter.snapshot().running);
        assert_eq!(messages(&adapter), [NoticeMessage::InputHandsFree]);
        assert!(input_captures(&adapter).is_empty());
    }

    /// The input devices captured and the pair each played, in order.
    fn input_pair_captures(adapter: &AudioAdapter<MockBackend>) -> Vec<(String, u16)> {
        adapter
            .audio
            .driver()
            .captures_started()
            .iter()
            .filter_map(|target| match target {
                CaptureTarget::Input { endpoint_id, pair } => Some((endpoint_id.clone(), *pair)),
                CaptureTarget::Loopback(_) | CaptureTarget::Mix(_) => None,
            })
            .collect()
    }

    // covers: S14
    #[test]
    fn an_input_channel_pair_restarts_capture_and_is_kept_per_device() {
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Interface (USB Audio)", "USB");
        adapter.audio.set_input_channels(MIC, 6);
        adapter.refresh_sources();
        adapter.select_source(&mic());
        let state = adapter.snapshot();
        let row = state.sources.last().expect("listed");
        assert_eq!((row.id.clone(), row.channels), (mic(), 6));
        assert_eq!(state.input_pair, 0);
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_running(true);
        assert_eq!(input_pair_captures(&adapter), [(MIC.to_owned(), 0)]);

        // Channels 3-4: capture starts again from them, and they're kept.
        adapter.select_input_pair(1);
        assert!(adapter.snapshot().running);
        assert_eq!(adapter.snapshot().input_pair, 1);
        assert_eq!(
            input_pair_captures(&adapter),
            [(MIC.to_owned(), 0), (MIC.to_owned(), 1)]
        );
        adapter.select_input_pair(1);
        assert_eq!(
            input_pair_captures(&adapter).len(),
            2,
            "the same pair again"
        );
        let saved = adapter.current_settings();
        assert_eq!(saved.input_pairs, BTreeMap::from([(MIC.to_owned(), 1)]));

        // The next launch plays the kept pair.
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        audio.connect_input(MIC, "Interface (USB Audio)", "USB");
        let mut restored = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        restored.restore(saved);
        restored.refresh_sources();
        turn_on(&mut restored, SPEAKERS);
        restored.set_running(true);
        assert_eq!(input_pair_captures(&restored), [(MIC.to_owned(), 1)]);

        // Back to 1-2, the device needs no entry; another source has no pair.
        adapter.select_input_pair(0);
        assert!(adapter.current_settings().input_pairs.is_empty());
        adapter.select_source("system");
        adapter.select_input_pair(2);
        assert_eq!(adapter.snapshot().input_pair, 0);
        assert!(adapter.current_settings().input_pairs.is_empty());
    }

    // covers: S14
    #[test]
    fn picking_the_pair_a_saved_pair_fell_back_to_keeps_the_pick_and_restarts_nothing() {
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Interface (USB Audio)", "USB");
        adapter.audio.set_input_channels(MIC, 8);
        adapter.refresh_sources();
        adapter.select_source(&mic());
        adapter.select_input_pair(3);
        adapter.audio.set_input_channels(MIC, 4);
        adapter.refresh_sources();
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_running(true);
        let before = input_pair_captures(&adapter).len();

        adapter.select_input_pair(0);
        assert!(adapter.snapshot().running);
        assert_eq!(
            input_pair_captures(&adapter).len(),
            before,
            "1-2 already plays"
        );
        assert!(
            adapter.current_settings().input_pairs.is_empty(),
            "the pick replaces 7-8"
        );
    }

    // covers: S12
    #[test]
    fn each_source_kind_comes_back_from_the_settings_file_and_none_saved_is_the_whole_system() {
        let with_mic = || {
            let mut adapter = adapter();
            adapter
                .audio
                .connect_input(MIC, "Microphone (USB Audio)", "USB");
            adapter.refresh_sources();
            adapter
        };
        let mut adapter = with_mic();
        for id in [player(), mic(), SYSTEM_KEY.to_owned()] {
            adapter.select_source(&id);
            let (saved, _) =
                Settings::from_json(&adapter.current_settings().to_json()).expect("read");
            let mut restored = with_mic();
            restored.restore(saved);
            restored.refresh_sources();
            assert_eq!(restored.snapshot().source_id, id);
        }
        let (saved, _) = Settings::from_json(r#"{"version": 3}"#).expect("read");
        assert_eq!(saved.source, SavedSource::System);
        let mut restored = with_mic();
        restored.restore(saved);
        restored.refresh_sources();
        assert_eq!(restored.snapshot().source_id, SYSTEM_KEY);
    }

    // covers: S355
    #[test]
    fn a_microphone_blocked_by_windows_privacy_settings_gets_its_own_notice() {
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Microphone (USB Audio)", "USB");
        adapter.refresh_sources();
        adapter.select_source(&mic());
        adapter
            .audio
            .refuse_captures(Some(BackendError::MicrophoneBlocked));
        // Switching a speaker on starts streaming.
        turn_on(&mut adapter, SPEAKERS);
        assert!(!adapter.snapshot().running);
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::MicrophoneBlocked {
                source: "Microphone (USB Audio)".to_owned()
            }]
        );
    }

    // covers: S329
    #[test]
    fn an_input_device_unplugged_while_streaming_shows_a_notice_until_it_is_back() {
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Microphone (USB Audio)", "USB");
        adapter.refresh_sources();
        turn_on(&mut adapter, SPEAKERS);
        adapter.select_source(&mic());
        adapter.set_running(true);
        assert!(adapter.snapshot().running);
        adapter.audio.disconnect_input(MIC);
        for _ in 0..20 {
            adapter.poll();
            assert!(adapter.snapshot().running, "streaming stays on");
        }
        assert_eq!(adapter.snapshot().source_id, mic(), "the choice stays");
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::InputNotConnected {
                source: "Microphone (USB Audio)".to_owned()
            }]
        );
        adapter
            .audio
            .connect_input(MIC, "Microphone (USB Audio)", "USB");
        for _ in 0..4 {
            adapter.poll();
        }
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        assert!(adapter.snapshot().running);
    }

    // covers: S329
    #[test]
    fn an_input_device_back_under_a_new_endpoint_id_becomes_the_source() {
        const MOVED: &str = "{0.0.1.00000000}.{mic-port-2}";
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Microphone (USB Audio)", "USB");
        adapter.refresh_sources();
        turn_on(&mut adapter, SPEAKERS);
        adapter.select_source(&mic());
        adapter.set_running(true);
        adapter.audio.disconnect_input(MIC);
        for _ in 0..10 {
            adapter.poll();
        }
        assert_eq!(messages(&adapter).len(), 1, "the not-connected notice");
        adapter
            .audio
            .connect_input(MOVED, "Microphone (2- USB Audio)", "USB");
        for _ in 0..4 {
            adapter.poll();
        }
        let state = adapter.snapshot();
        assert!(state.running);
        assert_eq!(state.source_id, format!("input:{MOVED}"));
        assert_eq!(adapter.chosen_name(), "Microphone (2- USB Audio)");
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S329
    #[test]
    fn an_input_followed_by_a_source_listing_opens_on_its_channel_pair() {
        const MOVED: &str = "{0.0.1.00000000}.{mic-port-2}";
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Interface (USB Audio)", "USB");
        adapter.audio.set_input_channels(MIC, 6);
        adapter.refresh_sources();
        turn_on(&mut adapter, SPEAKERS);
        adapter.select_source(&mic());
        adapter.set_running(true);
        adapter.select_input_pair(1);
        adapter.audio.disconnect_input(MIC);
        for _ in 0..10 {
            adapter.poll();
        }
        adapter
            .audio
            .connect_input(MOVED, "Interface (2- USB Audio)", "USB");
        adapter.audio.set_input_channels(MOVED, 6);
        // The source listing finds the device before a poll does.
        adapter.refresh_sources();
        for _ in 0..4 {
            adapter.poll();
        }
        assert_eq!(
            input_pair_captures(&adapter).last(),
            Some(&(MOVED.to_owned(), 1))
        );
        assert_eq!(adapter.snapshot().input_pair, 1);
    }

    // covers: S329
    #[test]
    fn an_input_device_away_never_follows_a_twin_plugged_in_while_it_played() {
        const TWIN: &str = "{0.0.1.00000000}.{mic-twin}";
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Microphone (USB Audio)", "USB");
        adapter.refresh_sources();
        turn_on(&mut adapter, SPEAKERS);
        adapter.select_source(&mic());
        adapter.set_running(true);
        adapter
            .audio
            .connect_input(TWIN, "Microphone (2- USB Audio)", "USB");
        for _ in 0..2 * SOURCE_POLLS {
            adapter.poll();
        }
        adapter.audio.disconnect_input(MIC);
        for _ in 0..10 {
            adapter.poll();
        }
        // Any later change of the devices lists the inputs again.
        adapter
            .audio
            .connect_input("{0.0.1.00000000}.{line-in}", "Line In", "HDAUDIO");
        for _ in 0..4 {
            adapter.poll();
        }
        assert_eq!(adapter.snapshot().source_id, mic());
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::InputNotConnected {
                source: "Microphone (USB Audio)".to_owned()
            }]
        );
    }

    // covers: S329
    #[test]
    fn a_channel_pair_picked_while_the_input_device_is_away_waits_for_it() {
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Interface (USB Audio)", "USB");
        adapter.audio.set_input_channels(MIC, 6);
        adapter.refresh_sources();
        turn_on(&mut adapter, SPEAKERS);
        adapter.select_source(&mic());
        adapter.set_running(true);
        adapter.audio.disconnect_input(MIC);
        for _ in 0..10 {
            adapter.poll();
        }
        let away = [NoticeMessage::InputNotConnected {
            source: "Interface (USB Audio)".to_owned(),
        }];
        assert_eq!(messages(&adapter), away);
        let noted = |adapter: &AudioAdapter<MockBackend>| {
            adapter
                .switched_from
                .as_ref()
                .map(|from| (from.chosen.key(), from.pair))
        };
        let before = noted(&adapter);
        adapter.select_input_pair(1);
        assert_eq!(noted(&adapter), before, "no switch to go back from");
        adapter.poll();
        let attempts = adapter.audio.driver().capture_attempts();
        for _ in 0..20 {
            adapter.poll();
            assert!(adapter.snapshot().running, "streaming stays on");
        }
        assert_eq!(
            adapter.audio.driver().capture_attempts(),
            attempts,
            "no timed tries"
        );
        assert_eq!(adapter.snapshot().source_id, mic());
        assert_eq!(adapter.snapshot().input_pair, 1);
        assert_eq!(messages(&adapter), away);
        adapter
            .audio
            .connect_input(MIC, "Interface (USB Audio)", "USB");
        adapter.audio.set_input_channels(MIC, 6);
        for _ in 0..4 {
            adapter.poll();
        }
        assert!(adapter.snapshot().running);
        assert_eq!(
            input_pair_captures(&adapter).last(),
            Some(&(MIC.to_owned(), 1))
        );
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S329
    #[test]
    fn picking_the_same_input_or_pair_while_the_device_is_away_keeps_the_notice() {
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Microphone (USB Audio)", "USB");
        adapter.refresh_sources();
        turn_on(&mut adapter, SPEAKERS);
        adapter.select_source(&mic());
        adapter.set_running(true);
        adapter.audio.disconnect_input(MIC);
        for _ in 0..10 {
            adapter.poll();
        }
        let away = [NoticeMessage::InputNotConnected {
            source: "Microphone (USB Audio)".to_owned(),
        }];
        assert_eq!(messages(&adapter), away);
        adapter.select_input_pair(0);
        assert_eq!(messages(&adapter), away, "the same pair");
        adapter.select_source(&mic());
        assert_eq!(messages(&adapter), away, "the same input");
    }

    // covers: S211, S381
    #[test]
    fn the_snapshot_shows_the_sources_and_outputs_listed() {
        let state = adapter().snapshot();
        assert!(!state.running);
        let sources: Vec<(&str, &str, SourceKind)> = state
            .sources
            .iter()
            .map(|s| (s.id.as_str(), s.name.as_str(), s.kind))
            .collect();
        assert_eq!(
            sources,
            [
                ("system", "All System Audio", SourceKind::System),
                ("app:2000:player.exe", "Player", SourceKind::App),
            ]
        );
        assert_eq!(state.source_id, "system");
        let ids: Vec<&str> = state.speakers.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["lc:headphones", "lc:speakers"]);
        let speakers = state.speaker("lc:speakers").unwrap();
        assert_eq!(speakers.name, "Speakers");
        assert!(!speakers.enabled && !speakers.auto_connect);
        assert_eq!(speakers.delay_ms, Some(0.0), "local outputs have a delay");
        assert_eq!(speakers.volume, DEFAULT_LOCAL_POSITION);
        assert_eq!(speakers.availability, Availability::Open);
        assert!(state.notices.is_empty() && state.zones.is_empty());
    }

    // covers: S381
    #[test]
    fn built_in_outputs_are_listed_under_this_pc() {
        let mut audio = MockBackend::empty();
        audio.connect_output_as("tv", "TV", OutputKind::Hdmi);
        audio.connect_output_as("jack", "Headphones", OutputKind::Headphones);
        audio.connect_output_as("internal", "Speakers", OutputKind::BuiltIn);
        audio.connect_output_as("bt", "Buds", OutputKind::Bluetooth);
        let state = AudioAdapter::new(audio, String::new, DebugLog::default()).snapshot();
        let (this_pc, connected) = state.layout();
        let rows = |list: &[&Speaker]| -> Vec<(String, SpeakerKind)> {
            list.iter().map(|s| (s.name.clone(), s.kind)).collect()
        };
        assert_eq!(
            rows(&this_pc),
            [
                ("Headphones".to_owned(), SpeakerKind::Headphones),
                ("Speakers".to_owned(), SpeakerKind::BuiltIn)
            ]
        );
        assert_eq!(
            rows(&connected),
            [
                ("Buds".to_owned(), SpeakerKind::Bluetooth),
                ("TV".to_owned(), SpeakerKind::Hdmi)
            ]
        );
    }

    // covers: S381
    #[test]
    fn a_usb_device_keeps_its_form_and_stays_under_connected_speakers() {
        let mut audio = MockBackend::empty();
        audio.connect_output_as("headset", "Headset", OutputKind::UsbHeadphones);
        audio.connect_output_as("desk", "Desk Speakers", OutputKind::UsbSpeakers);
        audio.connect_output_as("dac", "DAC", OutputKind::Usb);
        let state = AudioAdapter::new(audio, String::new, DebugLog::default()).snapshot();
        let (this_pc, connected) = state.layout();
        assert!(this_pc.is_empty(), "{this_pc:?}");
        let rows: Vec<(String, SpeakerKind)> =
            connected.iter().map(|s| (s.name.clone(), s.kind)).collect();
        assert_eq!(
            rows,
            [
                ("DAC".to_owned(), SpeakerKind::Usb),
                ("Desk Speakers".to_owned(), SpeakerKind::UsbSpeakers),
                ("Headset".to_owned(), SpeakerKind::UsbHeadphones)
            ]
        );
    }

    // covers: S122
    #[test]
    fn turning_a_speaker_on_starts_streaming_to_it() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        let state = adapter.snapshot();
        assert!(state.running);
        let speaker = state.speaker(&key(SPEAKERS)).unwrap();
        assert_eq!(state.speaker_state(speaker), SpeakerState::Playing);
        assert_eq!(playing(&adapter), [SPEAKERS]);
        assert_eq!(
            captures(&adapter),
            [(LoopbackMode::ExcludeTree, MOCK_OWN_PID)],
            "the whole system, without AudioSync"
        );
        turn_on(&mut adapter, HEADPHONES);
        assert_eq!(playing(&adapter), [HEADPHONES, SPEAKERS]);
        assert_eq!(captures(&adapter).len(), 1, "one session");
    }

    // covers: S118
    #[test]
    fn turning_the_last_speaker_off_stops_streaming() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        adapter.set_speaker_enabled(&key(SPEAKERS), false);
        assert!(adapter.snapshot().running);
        assert_eq!(playing(&adapter), [HEADPHONES]);
        adapter.set_speaker_enabled(&key(HEADPHONES), false);
        assert!(!adapter.snapshot().running);
        assert!(playing(&adapter).is_empty());
    }

    // covers: S162
    #[test]
    fn streaming_starts_with_every_speaker_off_and_the_first_one_on_plays() {
        let mut adapter = adapter();
        adapter.set_running(true);
        let snapshot = adapter.snapshot();
        assert!(snapshot.running, "no alert, no refusal");
        assert!(snapshot.no_speaker_on, "the speaker list says so");
        assert!(messages(&adapter).is_empty());
        // Switched on again while it streams, nothing changes.
        adapter.set_running(true);
        assert!(adapter.snapshot().running);
        turn_on(&mut adapter, SPEAKERS);
        let snapshot = adapter.snapshot();
        assert!(snapshot.running);
        assert!(!snapshot.no_speaker_on);
        assert_eq!(playing(&adapter), [SPEAKERS]);
        assert_eq!(captures(&adapter).len(), 1, "it joins the session");
        // The last speaker of the session goes off: it stops.
        adapter.set_speaker_enabled(&key(SPEAKERS), false);
        assert!(!adapter.snapshot().running);
        assert!(!adapter.snapshot().no_speaker_on);
    }

    // covers: S162
    #[test]
    fn a_speaker_that_fails_to_start_leaves_a_session_with_no_speaker_waiting() {
        let mut adapter = adapter();
        adapter.set_running(true);
        adapter
            .audio_mut()
            .fail_output(SPEAKERS, Some(BackendError::UnsupportedFormat));
        turn_on(&mut adapter, SPEAKERS);
        adapter.poll();
        let snapshot = adapter.snapshot();
        assert!(snapshot.running, "no speaker has played yet: it waits");
        assert!(snapshot.no_speaker_on);
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::SpeakerFailed {
                speaker: "Speakers".to_owned()
            }]
        );

        // One that played, then went off, ends the session.
        adapter.audio_mut().fail_output(SPEAKERS, None);
        turn_on(&mut adapter, SPEAKERS);
        assert_eq!(playing(&adapter), [SPEAKERS]);
        adapter.set_speaker_enabled(&key(SPEAKERS), false);
        assert!(!adapter.snapshot().running);
    }

    // covers: S162
    #[test]
    fn a_session_with_no_speaker_yet_waits_through_a_source_switch() {
        let mut adapter = adapter();
        adapter.set_running(true);
        adapter.select_source(&player());
        assert!(adapter.snapshot().running);
        adapter.poll();
        assert!(adapter.snapshot().running, "a poll stops nothing");
        assert!(messages(&adapter).is_empty());
    }

    // covers: S116, S136
    #[test]
    fn an_automatic_start_with_no_speaker_on_asks_for_one_first() {
        let mut adapter = adapter();
        assert!(!adapter.start_session(StartOrigin::AutoConnect));
        assert!(!adapter.snapshot().running);
        assert_eq!(messages(&adapter), [NoticeMessage::NoSpeaker]);
        assert_eq!(adapter.snapshot().notices[0].time, "09.41");
        adapter.set_running(true);
        assert!(messages(&adapter).is_empty(), "the user's start clears it");
    }

    // covers: S120
    #[test]
    fn picking_a_source_after_a_failed_automatic_start_lets_auto_connect_start_again() {
        let mut adapter = adapter();
        adapter.select_source(&player());
        adapter.audio_mut().quit_app(PLAYER_PID);
        adapter.poll();
        adapter.set_auto_connect(&key(HEADPHONES), true);
        let reconnect = |adapter: &mut AudioAdapter<MockBackend>| {
            adapter.audio_mut().disconnect_output(HEADPHONES);
            adapter.poll();
            adapter.audio_mut().connect_output(HEADPHONES, "Headphones");
            adapter.poll();
        };
        reconnect(&mut adapter);
        assert!(enabled(&adapter, HEADPHONES));
        assert!(!adapter.snapshot().running, "the player isn't running");

        adapter.select_source("system");
        assert!(
            !adapter.snapshot().running,
            "picking a source starts nothing"
        );
        reconnect(&mut adapter);
        assert!(adapter.snapshot().running, "auto-connect starts again");
    }

    // covers: S120
    #[test]
    fn picking_an_input_pair_ends_the_hold_of_a_failed_automatic_start() {
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Interface (USB Audio)", "USB");
        adapter.audio.set_input_channels(MIC, 6);
        adapter.refresh_sources();
        adapter.select_source(&mic());
        adapter.gate.start_failed(StartOrigin::AutoConnect);
        adapter.select_input_pair(1);
        assert!(adapter.gate.allows(StartOrigin::AutoConnect));
    }

    // covers: S120, S14
    #[test]
    fn picking_the_pair_a_saved_pair_fell_back_to_keeps_the_hold_of_a_failed_automatic_start() {
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Interface (USB Audio)", "USB");
        adapter.audio.set_input_channels(MIC, 8);
        adapter.refresh_sources();
        adapter.select_source(&mic());
        adapter.select_input_pair(3);
        adapter.audio.set_input_channels(MIC, 4);
        adapter.refresh_sources();
        adapter.gate.start_failed(StartOrigin::AutoConnect);
        adapter.select_input_pair(0);
        assert!(
            !adapter.gate.allows(StartOrigin::AutoConnect),
            "1-2 already plays, so nothing changed"
        );
    }

    // covers: S120, S212
    #[test]
    fn a_settings_file_read_late_keeps_the_hold_of_a_failed_automatic_start() {
        use crate::data_folder::KEEP_ASIDE_RETRY_POLLS;
        let (mut adapter, dir, path) = launch_with_settings_held("adapter-settings-held-hold");
        adapter.gate.start_failed(StartOrigin::AutoConnect);
        std::fs::remove_dir(&path).expect("the folder is removed");
        std::fs::rename(dir.join("held"), &path).expect("moved back");
        for _ in 0..KEEP_ASIDE_RETRY_POLLS {
            adapter.poll();
        }
        assert!(matches!(adapter.chosen, Chosen::App { .. }), "read");
        assert!(
            !adapter.gate.allows(StartOrigin::AutoConnect),
            "the file's source isn't the user's pick"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S162
    #[test]
    fn a_first_install_turns_the_pc_speakers_on_once() {
        let dir = test_dir("adapter-first-install");
        let path = dir.join(settings::FILE_NAME);
        let first = || {
            let mut audio = MockBackend::empty();
            audio.connect_output_as("hdmi", "TV", OutputKind::Hdmi);
            audio.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
            audio.connect_output_as(HEADPHONES, "Headphones", OutputKind::BuiltIn);
            audio.set_default_output(SPEAKERS);
            audio
        };
        let mut adapter = launch(first(), &path);
        adapter.poll();
        assert!(enabled(&adapter, SPEAKERS), "the default, built in");
        assert!(!enabled(&adapter, HEADPHONES));
        assert!(!enabled(&adapter, "hdmi"));
        assert!(!adapter.snapshot().running, "on, not streaming");
        adapter.set_speaker_enabled(&key(SPEAKERS), false);
        adapter.save_settings();

        // Turned off by the user, it stays off at the next launch.
        let mut adapter = launch(first(), &path);
        adapter.poll();
        assert!(!enabled(&adapter, SPEAKERS));

        // The TV is the default: the first built-in output listed instead.
        let other = dir.join("tv-default.json");
        let mut audio = first();
        audio.set_default_output("hdmi");
        let mut adapter = launch(audio, &other);
        adapter.poll();
        assert!(enabled(&adapter, HEADPHONES));
        assert!(!enabled(&adapter, "hdmi"));
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S162
    #[test]
    fn a_first_install_turns_a_cards_speaker_on_not_its_jack() {
        let dir = test_dir("adapter-first-install-card");
        let mut audio = tuned_audio(&[CARD_JACK, CARD_SPEAKER, "tv"]);
        audio.set_default_output("tv");
        let mut adapter = launch(audio, &dir.join(settings::FILE_NAME));
        adapter.poll();
        assert_eq!(adapter.audio.enabled_outputs(), [CARD_SPEAKER]);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S162
    #[test]
    fn a_config_from_before_turns_nothing_on() {
        let dir = test_dir("adapter-existing-config");
        let path = dir.join(settings::FILE_NAME);
        SettingsFile::at(path.clone())
            .save(&Settings::default())
            .unwrap();
        let mut audio = MockBackend::empty();
        audio.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
        let mut adapter = launch(audio, &path);
        adapter.poll();
        assert!(!enabled(&adapter, SPEAKERS), "an update keeps what was off");
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S122
    #[test]
    fn switching_streaming_off_keeps_the_speakers_on() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_running(false);
        let state = adapter.snapshot();
        assert!(!state.running);
        let speaker = state.speaker(&key(SPEAKERS)).unwrap();
        assert_eq!(state.speaker_state(speaker), SpeakerState::WillPlay);
        adapter.set_running(true);
        assert_eq!(playing(&adapter), [SPEAKERS]);
    }

    // covers: S71, S175, S176
    #[test]
    fn volumes_delays_and_the_master_reach_the_audio_backend() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        adapter.set_speaker_volume(&key(SPEAKERS), 30.0);
        adapter.set_speaker_delay(&key(SPEAKERS), 120.4);
        adapter.set_master_volume(50.0);
        let state = adapter.snapshot();
        let speaker = state.speaker(&key(SPEAKERS)).unwrap();
        assert_eq!(speaker.volume, 30.0);
        assert_eq!(speaker.delay_ms, Some(120.0), "whole milliseconds");
        assert_eq!(state.master_volume, 50.0);
        let params = adapter.audio.playing_params(SPEAKERS).unwrap();
        assert_eq!(
            params.delay_frames, 5_760,
            "120 ms after the headphones at 0, at 48 kHz"
        );
        assert_eq!(params.gain, output_gain(30.0, 50.0) as f32);

        adapter.set_speaker_enabled(&key(HEADPHONES), false);
        adapter.set_speaker_delay(&key(HEADPHONES), 99_999.0);
        let state = adapter.snapshot();
        assert_eq!(
            state.speaker(&key(HEADPHONES)).unwrap().delay_ms,
            Some(MAX_DELAY_MS),
            "a delay set while off is kept, within the limit"
        );
        adapter.set_speaker_delay(&key(HEADPHONES), -99_999.0);
        let state = adapter.snapshot();
        assert_eq!(
            state.speaker(&key(HEADPHONES)).unwrap().delay_ms,
            Some(MIN_DELAY_MS),
            "and down to −2000 ms for a speaker that sounds late"
        );
    }

    // covers: S72
    #[test]
    fn a_master_change_sets_the_gain_of_every_playing_output_and_of_no_other() {
        const DESK: &str = "desk";
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        audio.connect_output(HEADPHONES, "Headphones");
        audio.connect_output(DESK, "Desk");
        audio.add_app(PLAYER_PID, "player.exe");
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        adapter.set_speaker_volume(&key(SPEAKERS), 30.0);
        adapter.set_speaker_volume(&key(HEADPHONES), 80.0);

        for master in [50.0, 20.0] {
            adapter.set_master_volume(master);
            assert_eq!(playing(&adapter), [HEADPHONES, SPEAKERS], "none attached");
            let speakers = adapter.audio.playing_params(SPEAKERS).unwrap();
            assert_eq!(speakers.gain, output_gain(30.0, master) as f32);
            let headphones = adapter.audio.playing_params(HEADPHONES).unwrap();
            assert_eq!(headphones.gain, output_gain(80.0, master) as f32);
            assert!(adapter.audio.playing_params(DESK).is_none());
        }
    }

    // covers: S144
    #[test]
    fn all_speakers_off_then_one_on_starts_a_new_session_with_the_saved_settings() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        adapter.set_speaker_volume(&key(SPEAKERS), 30.0);
        adapter.set_speaker_delay(&key(SPEAKERS), 120.0);
        adapter.set_speaker_volume(&key(HEADPHONES), 60.0);
        adapter.set_master_volume(50.0);
        adapter.audio_mut().feed_capture(480);
        let old_ring = adapter.audio.driver().capture_ring().unwrap();
        let captures = adapter.audio.driver().captures_started().len();

        adapter.set_speaker_enabled(&key(SPEAKERS), false);
        adapter.set_speaker_enabled(&key(HEADPHONES), false);
        assert!(!adapter.snapshot().running, "the last one off stops it");
        assert!(adapter.audio.running_source().is_none());
        assert!(playing(&adapter).is_empty());

        turn_on(&mut adapter, SPEAKERS);
        assert!(adapter.snapshot().running);
        assert_eq!(
            adapter.audio.driver().captures_started().len(),
            captures + 1
        );
        let ring = adapter.audio.driver().capture_ring().unwrap();
        assert!(!std::sync::Arc::ptr_eq(&old_ring, &ring), "a fresh ring");
        assert_eq!(ring.frames_written(), 0);
        turn_on(&mut adapter, HEADPHONES);
        let speakers = adapter.audio.playing_params(SPEAKERS).unwrap();
        assert_eq!(speakers.delay_frames, 5_760, "120 ms at 48 kHz");
        assert_eq!(speakers.gain, output_gain(30.0, 50.0) as f32);
        let headphones = adapter.audio.playing_params(HEADPHONES).unwrap();
        assert_eq!(headphones.gain, output_gain(60.0, 50.0) as f32);
    }

    // covers: S112 (the controller's equivalents: start, stop, the running source, frames captured,
    // attach and detach, gain, delay, the equalizer, a lost output and both interruption kinds)
    #[test]
    fn every_engine_control_and_both_reports_go_through_the_backend() {
        let mut adapter = adapter();
        assert!(adapter.audio.running_source().is_none());
        turn_on(&mut adapter, SPEAKERS);
        assert!(adapter.audio.running_source().is_some(), "started");
        assert_eq!(adapter.audio.frames_captured(), 0);
        adapter.audio_mut().feed_capture(480);
        assert_eq!(adapter.audio.frames_captured(), 480);

        turn_on(&mut adapter, HEADPHONES);
        assert_eq!(playing(&adapter), [HEADPHONES, SPEAKERS], "attached");
        adapter.set_master_volume(50.0);
        adapter.set_speaker_volume(&key(SPEAKERS), 30.0);
        adapter.set_speaker_delay(&key(SPEAKERS), 120.0);
        let params = adapter.audio.playing_params(SPEAKERS).unwrap();
        assert_eq!(params.gain, output_gain(30.0, 50.0) as f32);
        assert_eq!(params.delay_frames, 5_760, "120 ms at 48 kHz");
        adapter.set_equalizer(EqSettings {
            enabled: true,
            preamp_db: 6.0,
            ..EqSettings::default()
        });
        let raised = 0.25 * 10f32.powf(6.0 / 20.0);
        // Past the 10 ms on ramp (S28) and the limiter's 2 ms delay (S26).
        adapter.audio_mut().feed_capture_level(960, 0.25);
        let fed = adapter.audio_mut().feed_capture_level(4, 0.25);
        assert!(fed.iter().all(|s| (s - raised).abs() < 1e-4), "{fed:?}");

        adapter.set_speaker_enabled(&key(HEADPHONES), false);
        assert_eq!(playing(&adapter), [SPEAKERS], "detached");
        adapter.set_running(false);
        assert!(adapter.audio.running_source().is_none(), "stopped");
        assert!(playing(&adapter).is_empty());
        adapter.set_running(true);
        turn_on(&mut adapter, HEADPHONES);
        assert_eq!(playing(&adapter), [HEADPHONES, SPEAKERS]);

        adapter.audio_mut().disconnect_output(HEADPHONES);
        adapter.poll();
        let lost = NoticeMessage::SpeakerLost {
            speaker: "Headphones".into(),
        };
        assert!(messages(&adapter).contains(&lost), "output gone");
        assert_eq!(playing(&adapter), [SPEAKERS]);

        // A capture Windows rebuilds, as a format change does on the Mac.
        let built = adapter.audio.driver().captures_started().len();
        adapter.audio_mut().fail_capture(BackendError::DeviceGone);
        for _ in 0..3 {
            adapter.poll();
        }
        assert!(adapter.snapshot().running, "streaming stays on");
        assert_eq!(adapter.audio.driver().captures_started().len(), built + 1);
        // A source lost for good.
        adapter.audio_mut().fail_capture(BackendError::System {
            call: "IAudioCaptureClient::GetBuffer",
            code: 1,
        });
        adapter.poll();
        assert!(!adapter.snapshot().running);
        assert!(messages(&adapter).contains(&NoticeMessage::CaptureLost));
    }

    // covers: S113 (on Windows the UI thread owns the adapter and polls it: what the audio side
    // reports reaches the UI only through that poll)
    #[test]
    fn what_the_audio_side_reports_waits_for_the_ui_threads_poll() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        adapter.audio_mut().disconnect_output(HEADPHONES);
        assert!(messages(&adapter).is_empty());
        assert_eq!(playing(&adapter), [HEADPHONES, SPEAKERS], "no poll yet");
        assert!(adapter.poll());
        let lost = NoticeMessage::SpeakerLost {
            speaker: "Headphones".into(),
        };
        assert_eq!(messages(&adapter), [lost]);
        assert_eq!(playing(&adapter), [SPEAKERS]);

        adapter.audio_mut().fail_capture(BackendError::System {
            call: "IAudioCaptureClient::GetBuffer",
            code: 1,
        });
        assert!(adapter.snapshot().running, "no poll yet");
        assert!(adapter.poll());
        assert!(!adapter.snapshot().running);
        assert!(messages(&adapter).contains(&NoticeMessage::CaptureLost));
    }

    // covers: S246
    #[test]
    fn a_zone_switches_its_present_members_together() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        adapter.new_zone(" Desk ").unwrap();
        let zone = adapter.snapshot().zones[0].clone();
        assert_eq!(zone.name, "Desk");
        let mut members = zone.members.clone();
        members.sort();
        assert_eq!(members, [key(HEADPHONES), key(SPEAKERS)]);

        adapter.toggle_zone(&zone.id);
        let state = adapter.snapshot();
        assert!(!state.running, "its speakers were the last ones on");
        assert_eq!(state.zone_state(&zone), SpeakerState::Off);

        adapter.toggle_zone(&zone.id);
        let state = adapter.snapshot();
        assert!(state.running);
        assert_eq!(state.zone_state(&zone), SpeakerState::Playing);
        assert_eq!(playing(&adapter), [HEADPHONES, SPEAKERS]);

        // An absent member goes off with its zone, so it stays off when it is back.
        adapter.audio_mut().disconnect_output(HEADPHONES);
        adapter.poll();
        adapter.toggle_zone(&zone.id);
        assert!(!enabled(&adapter, SPEAKERS));
        assert!(adapter.audio.enabled_outputs().is_empty());
        assert!(!adapter.snapshot().running);
    }

    // covers: S246
    #[test]
    fn a_zone_switched_off_turns_its_gone_airplay_member_off() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        adapter.poll();
        adapter.add_zone("Lounge", &[key(SPEAKERS), ap(&kitchen)]);
        // Gone while streaming is down: the sender drops it, so it isn't listed.
        adapter.audio_mut().fail_capture(BackendError::System {
            call: "IAudioCaptureClient::GetBuffer",
            code: 1,
        });
        adapter.poll();
        fake.gone(&kitchen);
        adapter.poll();
        turn_on(&mut adapter, HEADPHONES);
        assert!(adapter.snapshot().running);
        assert!(adapter.snapshot().speaker(&ap(&kitchen)).is_none());
        assert_eq!(adapter.audio.enabled_airplay(), [id_of(&kitchen)]);
        adapter.toggle_zone("zone:1");
        assert!(!enabled(&adapter, SPEAKERS));
        assert!(adapter.audio.enabled_airplay().is_empty());
    }

    // covers: S246
    #[test]
    fn a_zone_switched_off_turns_its_gone_cast_member_off() {
        let (mut adapter, fake) = cast_adapter();
        turn_on(&mut adapter, SPEAKERS);
        // Switched on after the browse lost it: unlisted, yet on (S339).
        fake.withdraw(CAST_KITCHEN, "Kitchen");
        adapter.poll();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        adapter.poll();
        adapter.add_zone("Lounge", &[key(SPEAKERS), cc(CAST_KITCHEN)]);
        adapter.audio_mut().fail_capture(BackendError::System {
            call: "IAudioCaptureClient::GetBuffer",
            code: 1,
        });
        adapter.poll();
        turn_on(&mut adapter, HEADPHONES);
        assert!(adapter.snapshot().running);
        assert!(adapter.snapshot().speaker(&cc(CAST_KITCHEN)).is_none());
        assert!(adapter.audio.cast_on());
        adapter.toggle_zone("zone:1");
        assert!(!enabled(&adapter, SPEAKERS));
        assert!(!adapter.audio.cast_on());
    }

    // covers: S150, S245
    #[test]
    fn a_new_zone_needs_a_speaker_that_is_on_and_names_can_change() {
        let mut adapter = adapter();
        assert_eq!(adapter.new_zone("Office"), Err(ZoneError::NoActiveSpeakers));
        turn_on(&mut adapter, HEADPHONES);
        adapter.new_zone("Office").unwrap();
        adapter.new_zone("Den").unwrap();
        let zones = adapter.snapshot().zones;
        let ids: Vec<&str> = zones.iter().map(|z| z.id.as_str()).collect();
        assert_eq!(ids, ["zone:1", "zone:2"]);
        assert!(zones[0].members.is_empty(), "the headphones moved to Den");
        assert_eq!(zones[1].members, [key(HEADPHONES)]);
        adapter.rename_zone("zone:1", "  ");
        adapter.rename_zone("zone:2", " Study ");
        let names: Vec<String> = adapter
            .snapshot()
            .zones
            .into_iter()
            .map(|z| z.name)
            .collect();
        assert_eq!(names, ["Office", "Study"], "a blank name keeps the old one");
        adapter.delete_zone("zone:1");
        assert_eq!(adapter.snapshot().zones.len(), 1);
    }

    // covers: S150, S228
    #[test]
    fn a_zone_name_is_cut_to_sixty_characters_like_a_speakers() {
        let mut adapter = adapter();
        turn_on(&mut adapter, HEADPHONES);
        adapter.new_zone("Office").unwrap();
        adapter.rename_zone("zone:1", &format!(" {}\n", "a".repeat(65)));
        let name = adapter.snapshot().zones[0].name.clone();
        assert_eq!(name, "a".repeat(crate::speaker_names::MAX_NAME_CHARS));
        adapter.rename_zone("zone:1", "Den\nStudy");
        assert_eq!(adapter.snapshot().zones[0].name, "Den Study");
    }

    // covers: S150
    #[test]
    fn a_new_zones_name_is_cleaned_as_a_renamed_ones() {
        let mut adapter = adapter();
        turn_on(&mut adapter, HEADPHONES);
        adapter.new_zone(&format!(" {}\n", "a".repeat(65))).unwrap();
        adapter.new_zone_with(&key(HEADPHONES), "Den\nStudy");
        let names: Vec<String> = adapter
            .snapshot()
            .zones
            .into_iter()
            .map(|z| z.name)
            .collect();
        let long = "a".repeat(crate::speaker_names::MAX_NAME_CHARS);
        assert_eq!(names, [long.as_str(), "Den Study"]);
    }

    // covers: S152, S245
    #[test]
    fn a_new_zone_lists_its_speakers_in_the_windows_order() {
        let (mut adapter, _fake, kitchen, _) = airplay_adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        adapter.new_zone("Downstairs").unwrap();
        assert_eq!(
            adapter.snapshot().zones[0].members,
            [ap(&kitchen), key(SPEAKERS)]
        );
    }

    // covers: S150, S245
    #[test]
    fn a_speaker_moves_between_zones_from_its_menu() {
        let mut adapter = adapter();
        turn_on(&mut adapter, HEADPHONES);
        adapter.new_zone("Desk").unwrap();
        adapter.new_zone_with(&key(SPEAKERS), "  ");
        let zones = adapter.snapshot().zones;
        assert_eq!(zones[1].name, "Zone 2", "a blank name is numbered");
        assert_eq!(zones[1].members, [key(SPEAKERS)]);
        adapter.move_to_zone(&key(SPEAKERS), "zone:1");
        let zones = adapter.snapshot().zones;
        assert_eq!(zones[0].members, [key(HEADPHONES), key(SPEAKERS)]);
        assert!(zones[1].members.is_empty());
        adapter.remove_from_zone(&key(HEADPHONES));
        adapter.set_zone_volume("zone:1", 140.0);
        let zone = adapter.snapshot().zones[0].clone();
        assert_eq!(zone.members, [key(SPEAKERS)]);
        assert_eq!(zone.volume, 100.0, "kept within 0 to 100");
        assert_eq!(adapter.current_settings().speaker_zones[0].volume, 100.0);
    }

    // covers: S142
    #[test]
    fn an_app_that_quits_stops_streaming_and_stays_chosen() {
        let mut adapter = adapter();
        // Linux's Stop, which Windows no longer has (S142).
        adapter.set_when_source_quits(WhenSourceQuits::Stop);
        adapter.select_source(&player());
        turn_on(&mut adapter, SPEAKERS);
        assert_eq!(
            captures(&adapter),
            [(LoopbackMode::IncludeTree, PLAYER_PID)]
        );

        adapter.audio_mut().quit_app(PLAYER_PID);
        assert!(adapter.poll());
        let state = adapter.snapshot();
        assert!(!state.running);
        let quit = NoticeMessage::SourceQuit {
            source: SourceName::Named("Player".into()),
        };
        assert_eq!(messages(&adapter), [quit]);
        assert_eq!(state.source_id, player(), "the choice stays");
        assert!(
            state
                .sources
                .iter()
                .any(|s| s.id == player() && s.name == "Player"),
            "and shows: {:?}",
            state.sources
        );
        assert!(enabled(&adapter, SPEAKERS), "the speakers stay on");

        adapter.set_running(true);
        assert!(!adapter.snapshot().running);
        let not_running = NoticeMessage::SourceNotRunning {
            source: SourceName::Named("Player".into()),
        };
        assert_eq!(messages(&adapter), [not_running]);
        assert_eq!(captures(&adapter).len(), 1, "nothing started");
    }

    /// AppDelegate+Engine.swift:393-396: the source is the whole system
    /// even when its capture can't start, and the notice says so.
    // covers: S227
    #[test]
    fn a_whole_system_that_cant_start_after_a_quit_is_still_the_source() {
        let mut adapter = adapter();
        adapter.set_when_source_quits(WhenSourceQuits::SwitchToSystem);
        adapter.select_source(&player());
        turn_on(&mut adapter, SPEAKERS);
        adapter
            .audio_mut()
            .refuse_next_capture(BackendError::DeviceGone);

        adapter.audio_mut().quit_app(PLAYER_PID);
        adapter.poll();
        adapter.poll();
        let state = adapter.snapshot();
        assert!(!state.running);
        assert_eq!(state.source_id, "system");
        let notices = messages(&adapter);
        assert!(
            matches!(notices[..], [NoticeMessage::SourceSwitched { .. }]),
            "{notices:?}"
        );
        assert!(
            !notices[0].reports_a_change(),
            "a warning, as nothing plays"
        );
    }

    // covers: S164, S227
    #[test]
    fn an_app_that_quits_gives_way_to_the_whole_system_when_the_setting_says_so() {
        let mut adapter = adapter();
        adapter.set_when_source_quits(WhenSourceQuits::SwitchToSystem);
        adapter.select_source(&player());
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);

        adapter.audio_mut().quit_app(PLAYER_PID);
        adapter.poll();
        adapter.poll();
        let state = adapter.snapshot();
        assert!(state.running, "streaming goes on");
        assert_eq!(
            captures(&adapter),
            [
                (LoopbackMode::IncludeTree, PLAYER_PID),
                (LoopbackMode::ExcludeTree, MOCK_OWN_PID),
            ]
        );
        assert_eq!(playing(&adapter), [HEADPHONES, SPEAKERS]);
        let switched = NoticeMessage::SourceSwitched {
            source: SourceName::Named("Player".into()),
            started: true,
        };
        assert_eq!(messages(&adapter), [switched]);
        assert_eq!(state.source_id, "system");
        let saved = adapter.current_settings();
        assert_eq!(saved.source, SavedSource::System, "the switch is kept");
        assert_eq!(saved.when_source_quits, "system");

        // The app starting again changes nothing (S227 c).
        adapter.audio_mut().add_app(2100, "player.exe");
        adapter.poll();
        assert_eq!(adapter.snapshot().source_id, "system");
        assert_eq!(captures(&adapter).len(), 2);
    }

    // covers: S141, S163, S227
    #[test]
    fn stopping_clears_the_notice_that_the_quit_app_gave_way_to_the_whole_system() {
        let mut adapter = adapter();
        adapter.set_when_source_quits(WhenSourceQuits::SwitchToSystem);
        adapter.select_source(&player());
        turn_on(&mut adapter, SPEAKERS);
        adapter.audio_mut().quit_app(PLAYER_PID);
        adapter.poll();
        adapter.poll();
        assert_eq!(messages(&adapter).len(), 1, "the switch notice is up");

        adapter.set_running(false);
        assert!(!adapter.snapshot().running);
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S141
    #[test]
    fn turning_the_last_speaker_off_clears_the_notice_that_the_quit_app_gave_way() {
        let mut adapter = adapter();
        adapter.set_when_source_quits(WhenSourceQuits::SwitchToSystem);
        adapter.select_source(&player());
        turn_on(&mut adapter, SPEAKERS);
        adapter.audio_mut().quit_app(PLAYER_PID);
        adapter.poll();
        adapter.poll();
        assert_eq!(messages(&adapter).len(), 1, "the switch notice is up");

        adapter.set_speaker_enabled(&key(SPEAKERS), false);
        assert!(!adapter.snapshot().running);
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S227
    #[test]
    fn the_setting_for_a_quitting_app_is_saved_and_restored() {
        let mut adapter = adapter();
        assert_eq!(
            adapter.snapshot().when_source_quits,
            WhenSourceQuits::SwitchToSystem
        );
        adapter.set_when_source_quits(WhenSourceQuits::SwitchToSystem);
        let saved = adapter.current_settings();
        let mut restored = AudioAdapter::new(
            MockBackend::empty(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        restored.restore(saved);
        assert_eq!(
            restored.snapshot().when_source_quits,
            WhenSourceQuits::SwitchToSystem
        );
    }

    // covers: S142, S227
    #[test]
    fn a_quit_always_switches_and_a_stored_stop_is_ignored() {
        let mut adapter = adapter();
        let mut saved = adapter.current_settings();
        saved.when_source_quits = WhenSourceQuits::Stop.stored().to_owned();
        adapter.restore(saved);
        adapter.select_source(&player());
        turn_on(&mut adapter, SPEAKERS);

        adapter.audio_mut().quit_app(PLAYER_PID);
        adapter.poll();
        adapter.poll();
        let state = adapter.snapshot();
        assert!(state.running, "{:?}", messages(&adapter));
        assert_eq!(state.source_id, "system");
    }

    // covers: S465
    #[test]
    fn resume_playback_after_sleep_is_off_by_default_and_saved_and_restored() {
        let mut adapter = adapter();
        assert!(!adapter.snapshot().resume_after_sleep);
        adapter.set_resume_after_sleep(true);
        let saved = adapter.current_settings();
        let mut restored = AudioAdapter::new(
            MockBackend::empty(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        restored.restore(saved);
        assert!(restored.snapshot().resume_after_sleep);
    }

    // covers: S483
    #[test]
    fn auto_disconnect_reaches_the_policy_clamped_and_is_saved_and_restored() {
        let mut adapter = adapter();
        assert!(!adapter.snapshot().release_when_quiet);
        assert_eq!(adapter.audio_mut().release_minutes(), None);
        adapter.set_release_when_quiet(true, 500);
        assert_eq!(adapter.snapshot().release_minutes, 240);
        assert_eq!(adapter.audio_mut().release_minutes(), Some(240));
        adapter.set_release_when_quiet(true, 0);
        assert_eq!(adapter.audio_mut().release_minutes(), Some(1));
        adapter.set_release_when_quiet(true, 45);
        let saved = adapter.current_settings();
        let mut restored = AudioAdapter::new(
            MockBackend::empty(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        restored.restore(saved);
        assert!(restored.snapshot().release_when_quiet);
        assert_eq!(restored.snapshot().release_minutes, 45);
        assert_eq!(restored.audio_mut().release_minutes(), Some(45));
        restored.set_release_when_quiet(false, 45);
        assert_eq!(restored.audio_mut().release_minutes(), None);
    }

    // covers: S380
    #[test]
    fn an_app_that_started_again_is_found_by_its_executable() {
        let mut adapter = adapter();
        adapter.select_source(&player());
        adapter.audio_mut().quit_app(PLAYER_PID);
        adapter.audio_mut().add_app(2100, "player.exe");
        turn_on(&mut adapter, SPEAKERS);
        assert!(adapter.snapshot().running);
        assert_eq!(captures(&adapter), [(LoopbackMode::IncludeTree, 2100)]);
        assert_eq!(adapter.snapshot().source_id, "app:2100:player.exe");
    }

    // covers: S380
    #[test]
    fn the_listed_app_is_followed_whatever_the_case_of_its_executable() {
        let mut adapter = adapter();
        adapter.select_source(&player());
        adapter.audio_mut().quit_app(PLAYER_PID);
        adapter.audio_mut().add_app(2100, "PLAYER.EXE");
        adapter.refresh_sources();
        assert_eq!(adapter.chosen.id(), SourceId::App { root_pid: 2100 });
    }

    // covers: S380
    #[test]
    fn another_app_with_the_process_id_of_one_that_quit_isnt_captured() {
        let mut adapter = adapter();
        adapter.select_source(&player());
        adapter.audio_mut().quit_app(PLAYER_PID);
        adapter.audio_mut().add_app(PLAYER_PID, "other.exe");
        turn_on(&mut adapter, SPEAKERS);
        assert!(!adapter.snapshot().running);
        assert!(captures(&adapter).is_empty());
        let not_running = NoticeMessage::SourceNotRunning {
            source: SourceName::Named("Player".into()),
        };
        assert_eq!(messages(&adapter), [not_running]);
        let state = adapter.snapshot();
        let ids: Vec<&str> = state.sources.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["system", "app:2000:other.exe", "app:2000:player.exe"]);
        assert_eq!(state.source_id, player());
    }

    // covers: S380
    #[test]
    fn an_app_without_an_audio_session_is_still_captured() {
        let mut adapter = adapter();
        adapter.select_source(&player());
        // Paused, it closed its stream, so the source list leaves it out.
        adapter.audio_mut().close_audio_session(PLAYER_PID);
        adapter.refresh_devices();
        assert_eq!(adapter.snapshot().source_id, player(), "the choice stays");

        turn_on(&mut adapter, SPEAKERS);
        assert!(adapter.snapshot().running);
        assert_eq!(
            captures(&adapter),
            [(LoopbackMode::IncludeTree, PLAYER_PID)]
        );
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S380
    #[test]
    fn an_app_opened_again_is_captured_before_it_plays() {
        let mut adapter = adapter();
        adapter.select_source(&player());
        adapter.audio_mut().quit_app(PLAYER_PID);
        adapter.audio_mut().add_silent_app(2100, "player.exe");
        turn_on(&mut adapter, SPEAKERS);
        let state = adapter.snapshot();
        assert!(state.running);
        assert_eq!(captures(&adapter), [(LoopbackMode::IncludeTree, 2100)]);
        assert_eq!(state.source_id, "app:2100:player.exe");
        assert!(
            state
                .sources
                .iter()
                .any(|s| s.id == state.source_id && s.name == "Player"),
            "it shows: {:?}",
            state.sources
        );
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S12
    #[test]
    fn a_running_app_with_a_window_is_offered_before_it_plays() {
        let mut adapter = adapter();
        adapter.audio_mut().add_windowed_app(2600, "spotify.exe");
        adapter.audio_mut().add_windowed_app(2700, "Spotify.exe");
        for (pid, host) in [
            (2800, "ApplicationFrameHost.exe"),
            (2810, "TextInputHost.exe"),
            (2820, "msedgewebview2.exe"),
            (2830, "SystemSettings.exe"),
            (2840, "ShellExperienceHost.exe"),
            (2850, "StartMenuExperienceHost.exe"),
            (2860, "RazerAppEngine.exe"),
        ] {
            adapter.audio_mut().add_windowed_app(pid, host);
        }
        adapter.refresh_devices();
        let names: Vec<String> = adapter
            .snapshot()
            .sources
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(
            names,
            ["All System Audio", "Player", "Spotify"],
            "hosts and helpers stay out"
        );
        let offered: Vec<_> = adapter
            .snapshot()
            .sources
            .into_iter()
            .filter(|s| s.name == "Spotify")
            .collect();
        assert_eq!(offered.len(), 1, "one entry per executable: {offered:?}");
        adapter.select_source(&offered[0].id);
        turn_on(&mut adapter, SPEAKERS);
        assert!(adapter.snapshot().running);
        assert_eq!(captures(&adapter), [(LoopbackMode::IncludeTree, 2600)]);
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S163
    #[test]
    fn a_new_source_while_streaming_starts_capture_again() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.select_source(&player());
        assert!(adapter.snapshot().running);
        assert_eq!(
            captures(&adapter),
            [
                (LoopbackMode::ExcludeTree, MOCK_OWN_PID),
                (LoopbackMode::IncludeTree, PLAYER_PID)
            ]
        );
        adapter.select_source(&player());
        assert_eq!(
            captures(&adapter).len(),
            2,
            "the same source changes nothing"
        );
    }

    // covers: S21
    #[test]
    fn capture_that_fails_while_streaming_stops_it_with_a_notice() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.audio_mut().fail_capture(BackendError::System {
            call: "IAudioCaptureClient::GetBuffer",
            code: 1,
        });
        assert!(adapter.poll());
        assert!(!adapter.snapshot().running);
        assert_eq!(messages(&adapter), [NoticeMessage::CaptureLost]);
    }

    // covers: S329
    #[test]
    fn capture_lost_to_a_windows_audio_restart_comes_back_without_a_notice() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.audio_mut().fail_capture(BackendError::DeviceGone);
        for _ in 0..3 {
            adapter.poll();
            assert!(adapter.snapshot().running, "streaming stays on");
        }
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        assert_eq!(adapter.audio.driver().captures_started().len(), 2);
        assert_eq!(playing(&adapter), [SPEAKERS]);
    }

    // covers: S333
    #[test]
    fn a_lost_capture_whose_input_is_busy_shows_the_capture_notice_until_it_runs() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.audio_mut().fail_capture(BackendError::DeviceGone);
        adapter
            .audio_mut()
            .refuse_captures(Some(BackendError::DeviceBusy));
        for _ in 0..10 {
            adapter.poll();
            assert!(adapter.snapshot().running, "streaming stays on");
        }
        assert_eq!(messages(&adapter), [NoticeMessage::CaptureFailed]);
        adapter.audio_mut().refuse_captures(None);
        for _ in 0..10 {
            adapter.poll();
        }
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        assert!(adapter.snapshot().running);
    }

    // covers: S121
    #[test]
    fn capture_that_cant_start_leaves_streaming_off_with_a_notice() {
        let mut adapter = adapter();
        adapter
            .audio_mut()
            .refuse_captures(Some(BackendError::DeviceGone));
        turn_on(&mut adapter, SPEAKERS);
        assert!(!adapter.snapshot().running);
        assert!(enabled(&adapter, SPEAKERS), "the speaker stays on");
        assert_eq!(messages(&adapter), [NoticeMessage::CaptureFailed]);
    }

    // covers: S121
    #[test]
    fn start_problems_name_the_chosen_app() {
        let mut adapter = adapter();
        adapter.select_source(&player());
        let player = || SourceName::Named("Player".to_owned());
        assert_eq!(
            adapter.start_problem(&BackendError::ContainsAudioSync),
            NoticeMessage::SourceRefused { source: player() }
        );
        assert_eq!(
            adapter.start_problem(&BackendError::OwnProcess),
            NoticeMessage::SourceRefused { source: player() }
        );
        assert_eq!(
            adapter.start_problem(&BackendError::SourceGone),
            NoticeMessage::SourceNotRunning { source: player() }
        );
        assert_eq!(
            adapter.start_problem(&BackendError::UnsupportedFormat),
            NoticeMessage::CaptureFailed
        );
    }

    // covers: S69
    #[test]
    fn an_output_that_cant_start_is_turned_off_with_a_notice() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter
            .audio_mut()
            .fail_output(HEADPHONES, Some(BackendError::UnsupportedFormat));
        turn_on(&mut adapter, HEADPHONES);
        assert!(!enabled(&adapter, HEADPHONES));
        assert!(adapter.snapshot().running, "the speakers play on");
        let failed = NoticeMessage::SpeakerFailed {
            speaker: "Headphones".into(),
        };
        assert_eq!(messages(&adapter), [failed]);

        // Turning it on again is a new attempt.
        adapter.audio_mut().fail_output(HEADPHONES, None);
        turn_on(&mut adapter, HEADPHONES);
        assert!(messages(&adapter).is_empty());
        assert_eq!(playing(&adapter), [HEADPHONES, SPEAKERS]);
    }

    // covers: S69
    #[test]
    fn streaming_stops_when_the_only_output_cant_start() {
        let mut adapter = adapter();
        adapter
            .audio_mut()
            .fail_output(SPEAKERS, Some(BackendError::UnsupportedFormat));
        turn_on(&mut adapter, SPEAKERS);
        assert!(!adapter.snapshot().running);
        assert!(!enabled(&adapter, SPEAKERS));
        let failed = NoticeMessage::SpeakerFailed {
            speaker: "Speakers".into(),
        };
        assert_eq!(messages(&adapter), [failed]);
    }

    // covers: S137
    #[test]
    fn an_unplugged_output_is_reported_until_it_is_back() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        adapter.audio_mut().disconnect_output(HEADPHONES);
        assert!(adapter.poll());
        let state = adapter.snapshot();
        assert!(state.running, "the speakers play on");
        assert!(state.speaker(&key(HEADPHONES)).is_none(), "not listed");
        let lost = NoticeMessage::SpeakerLost {
            speaker: "Headphones".into(),
        };
        assert_eq!(messages(&adapter), [lost]);

        adapter.audio_mut().connect_output(HEADPHONES, "Headphones");
        assert!(adapter.poll());
        assert!(messages(&adapter).is_empty(), "its cause is gone");
        assert_eq!(playing(&adapter), [HEADPHONES, SPEAKERS]);
    }

    // covers: S68
    #[test]
    fn a_replugged_speaker_keeps_its_unplugged_notice_until_it_plays() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        adapter.audio_mut().disconnect_output(HEADPHONES);
        adapter.poll();
        let lost = NoticeMessage::SpeakerLost {
            speaker: "Headphones".into(),
        };
        assert_eq!(messages(&adapter), std::slice::from_ref(&lost));

        // Listed again, its device doesn't open yet.
        adapter
            .audio_mut()
            .fail_output(HEADPHONES, Some(BackendError::DeviceGone));
        adapter.audio_mut().connect_output(HEADPHONES, "Headphones");
        adapter.poll();
        assert_eq!(playing(&adapter), [SPEAKERS]);
        assert_eq!(messages(&adapter), [lost]);

        adapter.audio_mut().fail_output(HEADPHONES, None);
        for _ in 0..6 {
            adapter.poll();
        }
        assert_eq!(playing(&adapter), [HEADPHONES, SPEAKERS]);
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S68
    #[test]
    fn the_unplugged_notice_ends_when_streaming_stops() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        adapter.audio_mut().disconnect_output(HEADPHONES);
        adapter.poll();
        assert_eq!(messages(&adapter).len(), 1, "lost");
        adapter.set_running(false);
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S68
    #[test]
    fn the_unplugged_notice_ends_when_its_speaker_is_switched_off_any_way() {
        type SwitchOff = fn(&mut AudioAdapter<MockBackend>);
        let ways: [(&str, SwitchOff); 3] = [
            ("its switch", |adapter| {
                adapter.set_speaker_enabled(&key(HEADPHONES), false);
            }),
            ("its zone", |adapter| adapter.toggle_zone("zone:1")),
            ("a preset", |adapter| {
                adapter.recall_preset("preset:1");
            }),
        ];
        for (way, switch_off) in ways {
            let mut adapter = adapter();
            adapter.audio_mut().connect_output("monitor", "Monitor");
            adapter.restore(Settings {
                speaker_zones: vec![zone(vec![key(HEADPHONES), key(SPEAKERS)])],
                speaker_presets: vec![saved_preset(&[
                    (key(SPEAKERS), None),
                    (key("monitor"), None),
                ])],
                ..Settings::default()
            });
            adapter.poll();
            for id in [SPEAKERS, HEADPHONES, "monitor"] {
                turn_on(&mut adapter, id);
            }
            adapter.audio_mut().disconnect_output(HEADPHONES);
            adapter.poll();
            assert_eq!(messages(&adapter).len(), 1, "{way}: lost");
            switch_off(&mut adapter);
            assert!(
                !adapter
                    .audio
                    .enabled_outputs()
                    .contains(&HEADPHONES.to_owned()),
                "{way}"
            );
            assert!(adapter.snapshot().running, "{way}: the others play on");
            assert!(
                messages(&adapter).is_empty(),
                "{way}: {:?}",
                messages(&adapter)
            );
        }
    }

    // covers: S137
    #[test]
    fn an_output_a_refresh_no_longer_lists_is_reported() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        // Its stream doesn't notice; the listing that the refresh asks for
        // does.
        adapter.audio_mut().disconnect_output_unnoticed(HEADPHONES);
        adapter.refresh_devices();
        let lost = NoticeMessage::SpeakerLost {
            speaker: "Headphones".into(),
        };
        assert_eq!(messages(&adapter), [lost]);
        assert_eq!(playing(&adapter), [SPEAKERS]);
    }

    // covers: S326
    #[test]
    fn a_stream_that_stalls_twice_in_a_row_is_reported_until_one_plays_five_seconds() {
        use crate::audio::render::{Stall, StallSign};
        let stall = Stall {
            span: std::time::Duration::from_secs(2),
            sign: StallSign::FullPadding,
        };
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.audio_mut().stall_renderer(SPEAKERS, stall);
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "a first stall isn't told");
        adapter.poll();
        adapter.audio_mut().stall_renderer(SPEAKERS, stall);
        adapter.poll();
        let lost = NoticeMessage::SpeakerLost {
            speaker: "Speakers".into(),
        };
        assert_eq!(messages(&adapter), [lost]);
        assert!(enabled(&adapter, SPEAKERS), "it stays on");

        // Ten seconds on it plays again, and after five more the notice goes.
        for _ in 0..20 {
            adapter.poll();
        }
        assert_eq!(playing(&adapter), [SPEAKERS]);
        assert_eq!(messages(&adapter).len(), 1, "not yet");
        for _ in 0..10 {
            adapter.poll();
        }
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S347
    #[test]
    fn a_struggling_output_posts_its_notice_and_unlisting_it_clears_it() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        for id in [SPEAKERS, HEADPHONES] {
            adapter.handle(BackendEvent::OutputStruggling { id: id.into() });
        }
        assert!(enabled(&adapter, SPEAKERS), "it plays on");
        assert_eq!(
            messages(&adapter),
            [
                NoticeMessage::SpeakerStruggling {
                    speaker: "Headphones".into(),
                },
                NoticeMessage::SpeakerStruggling {
                    speaker: "Speakers".into(),
                },
            ]
        );
        // Switched off or stopped, the controller tells it plays again.
        adapter.handle(BackendEvent::OutputPlaysAgain {
            id: HEADPHONES.into(),
        });
        adapter.audio_mut().disconnect_output(SPEAKERS);
        adapter.poll();
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::SpeakerLost {
                speaker: "Speakers".into(),
            }]
        );
    }

    // covers: S331
    #[test]
    fn a_speaker_windows_keeps_refusing_shows_the_lost_notice_until_it_plays() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.audio_mut().end_renderer(SPEAKERS);
        adapter
            .audio_mut()
            .fail_output(SPEAKERS, Some(BackendError::DeviceGone));
        for _ in 0..60 {
            adapter.poll();
        }
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        adapter.poll();
        let lost = NoticeMessage::SpeakerLost {
            speaker: "Speakers".into(),
        };
        assert_eq!(messages(&adapter), [lost]);
        assert!(enabled(&adapter, SPEAKERS), "it stays on");

        // It answers at the try three seconds on, and the notice goes.
        adapter.audio_mut().fail_output(SPEAKERS, None);
        for _ in 0..6 {
            adapter.poll();
        }
        assert_eq!(playing(&adapter), [SPEAKERS]);
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S330, S331
    #[test]
    fn a_stream_that_resets_while_its_device_stays_gets_no_notice() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        // A format change: the stream ends, and opening it again fails for a
        // moment as if the device were gone.
        adapter.audio_mut().end_renderer(SPEAKERS);
        adapter
            .audio_mut()
            .fail_output(SPEAKERS, Some(BackendError::DeviceGone));
        adapter.poll();
        assert!(playing(&adapter).is_empty());
        assert!(enabled(&adapter, SPEAKERS), "it stays on");
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));

        adapter.audio_mut().fail_output(SPEAKERS, None);
        adapter.poll();
        adapter.poll();
        assert_eq!(playing(&adapter), [SPEAKERS]);
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S68, S331
    #[test]
    fn a_speaker_whose_stream_dies_before_its_device_leaves_the_list_is_reported() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        // The stream dies and can't open again while Windows still lists the
        // device: no notice yet, as for a format change.
        adapter.audio_mut().end_renderer(HEADPHONES);
        adapter
            .audio_mut()
            .fail_output(HEADPHONES, Some(BackendError::DeviceGone));
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));

        // Then Windows drops it from the list.
        adapter.audio_mut().disconnect_output_unnoticed(HEADPHONES);
        assert!(adapter.poll());
        assert!(adapter.snapshot().speaker(&key(HEADPHONES)).is_none());
        let lost = NoticeMessage::SpeakerLost {
            speaker: "Headphones".into(),
        };
        assert_eq!(messages(&adapter), [lost]);
    }

    /// The endpoint IDs Windows gives one USB DAC in three USB ports.
    const DAC_PORT_1: &str = "usb-dac-port-1";
    const DAC_PORT_2: &str = "usb-dac-port-2";
    const DAC_PORT_3: &str = "usb-dac-port-3";

    /// Plugs the USB DAC in under `endpoint_id`, and polls.
    fn plug_dac(adapter: &mut AudioAdapter<MockBackend>, endpoint_id: &str) {
        adapter
            .audio_mut()
            .connect_output_as(endpoint_id, "USB DAC", OutputKind::Usb);
        adapter.poll();
    }

    fn unplug(adapter: &mut AudioAdapter<MockBackend>, endpoint_id: &str) {
        adapter.audio_mut().disconnect_output(endpoint_id);
        adapter.poll();
    }

    // covers: S162
    #[test]
    fn a_speaker_on_that_wasnt_listed_since_launch_doesnt_count_as_on() {
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        audio.add_app(PLAYER_PID, "player.exe");
        // Saved as on under an endpoint ID Windows no longer lists: the DAC
        // went to another USB port while AudioSync wasn't running.
        audio.set_output_enabled(DAC_PORT_1, true).unwrap();
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        adapter.set_running(true);
        assert!(
            adapter.snapshot().no_speaker_on,
            "it isn't listed, so it isn't on"
        );

        turn_on(&mut adapter, SPEAKERS);
        assert!(adapter.snapshot().running);
        // Every speaker the user can see is off: streaming stops.
        adapter.set_speaker_enabled(&key(SPEAKERS), false);
        assert!(!adapter.snapshot().running);

        // It kept its switch: listed, it counts and plays.
        plug_dac(&mut adapter, DAC_PORT_1);
        assert!(enabled(&adapter, DAC_PORT_1));
        adapter.set_running(true);
        assert_eq!(playing(&adapter), [DAC_PORT_1]);
    }

    // covers: S384
    #[test]
    fn a_usb_speaker_plugged_into_another_port_keeps_its_settings_under_its_new_id() {
        let mut adapter = adapter();
        plug_dac(&mut adapter, DAC_PORT_1);
        turn_on(&mut adapter, DAC_PORT_1);
        adapter.set_speaker_volume(&key(DAC_PORT_1), 35.0);
        adapter.set_speaker_delay(&key(DAC_PORT_1), 120.0);
        adapter.set_auto_connect(&key(DAC_PORT_1), true);
        adapter.new_zone("Desk").unwrap();
        adapter.poll();

        // Into another port: Windows lists it under a new endpoint ID.
        unplug(&mut adapter, DAC_PORT_1);
        let lost = NoticeMessage::SpeakerLost {
            speaker: "USB DAC".into(),
        };
        assert_eq!(messages(&adapter), [lost]);
        plug_dac(&mut adapter, DAC_PORT_2);
        let dac = speaker_of(&adapter, &key(DAC_PORT_2));
        assert!(dac.enabled);
        assert_eq!(dac.volume, 35.0);
        assert_eq!(dac.delay_ms, Some(120.0));
        assert!(dac.auto_connect);
        assert_eq!(adapter.snapshot().zones[0].members, [key(DAC_PORT_2)]);
        assert_eq!(playing(&adapter), [DAC_PORT_2]);
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        assert_eq!(
            adapter.audio.enabled_outputs(),
            [DAC_PORT_2],
            "the old ID is forgotten"
        );
        let saved = adapter.current_settings();
        assert!(!saved.outputs.contains_key(DAC_PORT_1));
        assert!(!saved.auto_connect.contains(&key(DAC_PORT_1)));

        // Back in the first port, the settings follow it again.
        unplug(&mut adapter, DAC_PORT_2);
        plug_dac(&mut adapter, DAC_PORT_1);
        let dac = speaker_of(&adapter, &key(DAC_PORT_1));
        assert!(dac.enabled);
        assert_eq!(dac.volume, 35.0);
        assert_eq!(playing(&adapter), [DAC_PORT_1]);
        // And into a third: the IDs it left behind hold nothing anymore.
        unplug(&mut adapter, DAC_PORT_1);
        plug_dac(&mut adapter, DAC_PORT_3);
        assert!(enabled(&adapter, DAC_PORT_3));
        assert_eq!(playing(&adapter), [DAC_PORT_3]);
    }

    // covers: S384
    #[test]
    fn settings_follow_a_new_id_only_from_the_one_absent_speaker_of_its_name() {
        let mut adapter = adapter();
        // Two DACs of the same model, both on: one plugged in under a new ID
        // while the other is still listed stays a new speaker.
        plug_dac(&mut adapter, DAC_PORT_1);
        turn_on(&mut adapter, DAC_PORT_1);
        plug_dac(&mut adapter, DAC_PORT_2);
        assert!(!enabled(&adapter, DAC_PORT_2));
        turn_on(&mut adapter, DAC_PORT_2);

        // Both unplugged, a third port could be either: a new speaker.
        unplug(&mut adapter, DAC_PORT_1);
        unplug(&mut adapter, DAC_PORT_2);
        plug_dac(&mut adapter, DAC_PORT_3);
        assert!(!enabled(&adapter, DAC_PORT_3));
        assert_eq!(adapter.audio.enabled_outputs(), [DAC_PORT_1, DAC_PORT_2]);
    }

    // covers: S384
    #[test]
    fn a_new_id_doesnt_take_settings_when_an_untouched_twin_left_too() {
        let mut adapter = adapter();
        // Two DACs of the same model: only the first was ever set.
        plug_dac(&mut adapter, DAC_PORT_1);
        turn_on(&mut adapter, DAC_PORT_1);
        adapter.set_speaker_volume(&key(DAC_PORT_1), 35.0);
        plug_dac(&mut adapter, DAC_PORT_2);

        // Both unplugged, the untouched one into a third port: it could be
        // either of them, so it is a new speaker.
        unplug(&mut adapter, DAC_PORT_1);
        unplug(&mut adapter, DAC_PORT_2);
        plug_dac(&mut adapter, DAC_PORT_3);
        assert!(!enabled(&adapter, DAC_PORT_3));
        assert_eq!(adapter.audio.enabled_outputs(), [DAC_PORT_1]);

        // The first one, back in its port, still has its settings.
        plug_dac(&mut adapter, DAC_PORT_1);
        let dac = speaker_of(&adapter, &key(DAC_PORT_1));
        assert!(dac.enabled);
        assert_eq!(dac.volume, 35.0);
    }

    /// Plugs a USB device in under `endpoint_id`, listed as `name`, and
    /// polls.
    fn plug_named(adapter: &mut AudioAdapter<MockBackend>, endpoint_id: &str, name: &str) {
        adapter
            .audio_mut()
            .connect_output_as(endpoint_id, name, OutputKind::Usb);
        adapter.poll();
    }

    // covers: S384
    #[test]
    fn a_usb_speaker_windows_numbers_in_another_port_keeps_its_settings() {
        let mut adapter = adapter();
        plug_named(&mut adapter, DAC_PORT_1, "Speakers (Thronmax MDrill)");
        turn_on(&mut adapter, DAC_PORT_1);
        adapter.set_speaker_volume(&key(DAC_PORT_1), 35.0);
        adapter.set_speaker_delay(&key(DAC_PORT_1), 120.0);

        // In another port, Windows numbers it: still the same device.
        unplug(&mut adapter, DAC_PORT_1);
        plug_named(&mut adapter, DAC_PORT_2, "Speakers (2- Thronmax MDrill)");
        let dac = speaker_of(&adapter, &key(DAC_PORT_2));
        assert!(dac.enabled);
        assert_eq!(dac.volume, 35.0);
        assert_eq!(dac.delay_ms, Some(120.0));
        assert_eq!(playing(&adapter), [DAC_PORT_2]);
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        assert_eq!(adapter.audio.enabled_outputs(), [DAC_PORT_2]);

        // Back in the first port without the number, they follow it again.
        unplug(&mut adapter, DAC_PORT_2);
        plug_named(&mut adapter, DAC_PORT_1, "Speakers (Thronmax MDrill)");
        assert!(enabled(&adapter, DAC_PORT_1));
        assert_eq!(speaker_of(&adapter, &key(DAC_PORT_1)).volume, 35.0);
    }

    // covers: S384
    #[test]
    fn only_the_number_windows_puts_inside_the_parentheses_is_ignored() {
        for (name, plain) in [
            (
                "Speakers (2- Thronmax MDrill)",
                "Speakers (Thronmax MDrill)",
            ),
            ("Speakers (12- USB DAC)", "Speakers (USB DAC)"),
            ("Speakers (USB DAC)", "Speakers (USB DAC)"),
            ("Speakers (Realtek(R) Audio)", "Speakers (Realtek(R) Audio)"),
            ("Speakers (2-USB DAC)", "Speakers (2-USB DAC)"),
            ("Speakers (2 USB DAC)", "Speakers (2 USB DAC)"),
            ("2- USB DAC", "2- USB DAC"),
            ("Speakers (", "Speakers ("),
            ("", ""),
        ] {
            assert_eq!(super::unnumbered(name), plain, "{name:?}");
        }
    }

    // covers: S384
    #[test]
    fn twins_windows_numbers_apart_still_count_as_twins() {
        let mut adapter = adapter();
        // Two DACs of the same model: Windows numbers the second one.
        plug_named(&mut adapter, DAC_PORT_1, "Speakers (USB DAC)");
        turn_on(&mut adapter, DAC_PORT_1);
        plug_named(&mut adapter, DAC_PORT_2, "Speakers (2- USB DAC)");
        assert!(!enabled(&adapter, DAC_PORT_2));

        // Both unplugged, one in a third port could be either: a new
        // speaker, numbered or not.
        unplug(&mut adapter, DAC_PORT_1);
        unplug(&mut adapter, DAC_PORT_2);
        plug_named(&mut adapter, DAC_PORT_3, "Speakers (USB DAC)");
        assert!(!enabled(&adapter, DAC_PORT_3));
        assert_eq!(adapter.audio.enabled_outputs(), [DAC_PORT_1]);
    }

    // covers: S384
    #[test]
    fn twins_windows_numbers_apart_that_appear_together_dont_take_settings() {
        const DAC_PORT_4: &str = "usb-dac-port-4";
        let mut adapter = adapter();
        plug_named(&mut adapter, DAC_PORT_1, "Speakers (USB DAC)");
        turn_on(&mut adapter, DAC_PORT_1);
        unplug(&mut adapter, DAC_PORT_1);
        // Two of the model appear in one listing, one numbered by Windows:
        // either could be the one that left.
        let audio = adapter.audio_mut();
        audio.connect_output_as(DAC_PORT_3, "Speakers (USB DAC)", OutputKind::Usb);
        audio.connect_output_as(DAC_PORT_4, "Speakers (2- USB DAC)", OutputKind::Usb);
        adapter.poll();
        assert!(!enabled(&adapter, DAC_PORT_3));
        assert!(!enabled(&adapter, DAC_PORT_4));
        assert_eq!(adapter.audio.enabled_outputs(), [DAC_PORT_1]);
    }

    // covers: S384
    #[test]
    fn a_port_a_moved_speaker_left_counts_as_new_only_until_it_is_listed_again() {
        let mut adapter = adapter();
        plug_dac(&mut adapter, DAC_PORT_1);
        turn_on(&mut adapter, DAC_PORT_1);
        unplug(&mut adapter, DAC_PORT_1);
        plug_dac(&mut adapter, DAC_PORT_2);
        assert!(enabled(&adapter, DAC_PORT_2), "its settings followed it");

        // A second DAC of the model, in the port the first one left, while
        // the first one is still listed: a new speaker.
        plug_dac(&mut adapter, DAC_PORT_1);
        assert!(!enabled(&adapter, DAC_PORT_1));
        // Both unplugged, the second one back in that port: listed before,
        // it is that second DAC again, not the first one.
        unplug(&mut adapter, DAC_PORT_1);
        unplug(&mut adapter, DAC_PORT_2);
        plug_dac(&mut adapter, DAC_PORT_1);
        assert!(!enabled(&adapter, DAC_PORT_1));
        assert_eq!(adapter.audio.enabled_outputs(), [DAC_PORT_2]);
    }

    /// Two displays of the same model on HDMI.
    const MONITOR_A: &str = "hdmi-monitor-a";
    const MONITOR_B: &str = "hdmi-monitor-b";

    fn connect_monitor(adapter: &mut AudioAdapter<MockBackend>, endpoint_id: &str) {
        adapter
            .audio_mut()
            .connect_output_as(endpoint_id, "LG HDR 4K", OutputKind::Hdmi);
        adapter.poll();
    }

    // covers: S384
    #[test]
    fn a_twin_listed_before_that_comes_back_first_doesnt_take_the_others_settings() {
        let mut adapter = adapter();
        connect_monitor(&mut adapter, MONITOR_A);
        connect_monitor(&mut adapter, MONITOR_B);
        turn_on(&mut adapter, MONITOR_A);
        adapter.set_auto_connect(&key(MONITOR_A), true);
        adapter.new_zone("Desk").unwrap();
        adapter.poll();

        // The displays sleep: both leave the list, and the one never set
        // wakes first, under the endpoint ID it had.
        unplug(&mut adapter, MONITOR_A);
        unplug(&mut adapter, MONITOR_B);
        connect_monitor(&mut adapter, MONITOR_B);
        let b = speaker_of(&adapter, &key(MONITOR_B));
        assert!(!b.enabled);
        assert!(!b.auto_connect);
        assert_eq!(adapter.audio.enabled_outputs(), [MONITOR_A]);
        assert_eq!(adapter.snapshot().zones[0].members, [key(MONITOR_A)]);
        let saved = adapter.current_settings();
        assert!(saved.auto_connect.contains(&key(MONITOR_A)));

        // The other one wakes too, with everything that was set for it.
        connect_monitor(&mut adapter, MONITOR_A);
        let a = speaker_of(&adapter, &key(MONITOR_A));
        assert!(a.enabled);
        assert!(a.auto_connect);
        assert!(!speaker_of(&adapter, &key(MONITOR_B)).enabled);
    }

    // covers: S384
    #[test]
    fn a_new_speaker_of_another_kind_doesnt_take_the_settings_of_one_with_its_name() {
        let mut adapter = adapter();
        plug_dac(&mut adapter, DAC_PORT_1);
        turn_on(&mut adapter, DAC_PORT_1);
        unplug(&mut adapter, DAC_PORT_1);
        adapter
            .audio_mut()
            .connect_output_as(DAC_PORT_2, "USB DAC", OutputKind::Bluetooth);
        adapter.poll();
        assert!(!enabled(&adapter, DAC_PORT_2));
        assert_eq!(adapter.audio.enabled_outputs(), [DAC_PORT_1]);
    }

    // covers: S331
    #[test]
    fn a_speaker_another_app_holds_stays_on_with_a_notice_until_it_is_free() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter
            .audio_mut()
            .fail_output(HEADPHONES, Some(BackendError::DeviceBusy));
        turn_on(&mut adapter, HEADPHONES);
        adapter.poll();
        assert!(enabled(&adapter, HEADPHONES), "it stays on");
        assert!(adapter.snapshot().running);
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::SpeakerBusy {
                speaker: "Headphones".into(),
            }]
        );
        assert_eq!(playing(&adapter), [SPEAKERS]);

        adapter.audio_mut().fail_output(HEADPHONES, None);
        poll_until_busy_retried(&mut adapter);
        assert_eq!(playing(&adapter), [HEADPHONES, SPEAKERS]);
        assert!(messages(&adapter).is_empty(), "its cause is gone");
    }

    fn state_of(adapter: &AudioAdapter<MockBackend>, id: &str) -> SpeakerState {
        let state = adapter.snapshot();
        state.speaker_state(state.speaker(id).expect("listed"))
    }

    // covers: S331
    #[test]
    fn a_busy_speaker_row_waits_for_its_device_until_it_plays_or_is_turned_off() {
        let waiting = SpeakerState::Waiting(ui_model::Waiting::ForDevice);
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter
            .audio_mut()
            .fail_output(HEADPHONES, Some(BackendError::DeviceBusy));
        turn_on(&mut adapter, HEADPHONES);
        adapter.poll();
        assert_eq!(state_of(&adapter, &key(HEADPHONES)), waiting);
        assert_eq!(state_of(&adapter, &key(SPEAKERS)), SpeakerState::Playing);
        // The row keeps saying so after the notice is dismissed.
        adapter.dismiss_all_notices();
        adapter.poll();
        assert_eq!(state_of(&adapter, &key(HEADPHONES)), waiting);
        // Free again, it plays.
        adapter.audio_mut().fail_output(HEADPHONES, None);
        poll_until_busy_retried(&mut adapter);
        assert_eq!(playing(&adapter), [HEADPHONES, SPEAKERS]);
        assert_eq!(state_of(&adapter, &key(HEADPHONES)), SpeakerState::Playing);

        // Busy again after a new start, then turned off: off, and turned on
        // with its device free it doesn't wait.
        adapter
            .audio_mut()
            .fail_output(HEADPHONES, Some(BackendError::DeviceBusy));
        adapter.set_speaker_enabled(&key(HEADPHONES), false);
        turn_on(&mut adapter, HEADPHONES);
        adapter.poll();
        assert_eq!(state_of(&adapter, &key(HEADPHONES)), waiting);
        adapter.set_speaker_enabled(&key(HEADPHONES), false);
        assert_eq!(state_of(&adapter, &key(HEADPHONES)), SpeakerState::Off);
        adapter.audio_mut().fail_output(HEADPHONES, None);
        turn_on(&mut adapter, HEADPHONES);
        assert_eq!(state_of(&adapter, &key(HEADPHONES)), SpeakerState::Playing);
    }

    // covers: S331
    #[test]
    fn the_only_speaker_being_busy_keeps_streaming_on() {
        let mut adapter = adapter();
        adapter
            .audio_mut()
            .fail_output(SPEAKERS, Some(BackendError::DeviceBusy));
        turn_on(&mut adapter, SPEAKERS);
        adapter.poll();
        assert!(adapter.snapshot().running, "it plays once it's free");
        assert!(enabled(&adapter, SPEAKERS));
        adapter.audio_mut().fail_output(SPEAKERS, None);
        poll_until_busy_retried(&mut adapter);
        assert_eq!(playing(&adapter), [SPEAKERS]);
    }

    /// Polls for as long as a busy speaker waits for its next try: about
    /// three seconds, six polls.
    fn poll_until_busy_retried(adapter: &mut AudioAdapter<MockBackend>) {
        for _ in 0..6 {
            adapter.poll();
        }
    }

    // covers: S383
    #[test]
    fn an_auto_connect_speaker_that_appears_is_turned_on_and_plays() {
        let mut adapter = adapter();
        adapter.set_auto_connect(&key(HEADPHONES), true);
        let state = adapter.snapshot();
        assert!(state.speaker(&key(HEADPHONES)).unwrap().auto_connect);
        assert!(
            !enabled(&adapter, HEADPHONES),
            "marking it turns nothing on"
        );

        adapter.audio_mut().disconnect_output(HEADPHONES);
        adapter.poll();
        adapter.audio_mut().connect_output(HEADPHONES, "Headphones");
        assert!(adapter.poll());
        assert!(enabled(&adapter, HEADPHONES));
        assert!(adapter.snapshot().running);
        assert_eq!(playing(&adapter), [HEADPHONES]);
    }

    // covers: S120, S383
    #[test]
    fn auto_connect_doesnt_restart_streaming_the_user_switched_off() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_running(false);
        adapter.set_auto_connect(&key(HEADPHONES), true);
        adapter.audio_mut().disconnect_output(HEADPHONES);
        adapter.poll();
        adapter.audio_mut().connect_output(HEADPHONES, "Headphones");
        adapter.poll();
        assert!(
            enabled(&adapter, HEADPHONES),
            "on, to play at the next start"
        );
        assert!(!adapter.snapshot().running);
    }

    // covers: S383
    #[test]
    fn an_auto_connect_speaker_that_cant_start_posts_no_start_notice() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_auto_connect(&key(HEADPHONES), true);
        unplug(&mut adapter, HEADPHONES);
        assert!(adapter.snapshot().running);
        for id in [SPEAKERS, HEADPHONES] {
            adapter
                .audio_mut()
                .fail_output(id, Some(BackendError::UnsupportedFormat));
        }
        // Speakers can't restart in the pass that switches Headphones on, so
        // the failed auto-connect leaves no speaker on.
        adapter.audio_mut().end_renderer(SPEAKERS);
        adapter.audio_mut().connect_output(HEADPHONES, "Headphones");
        adapter.poll();
        assert!(!adapter.snapshot().running);
        assert_eq!(
            messages(&adapter),
            [
                NoticeMessage::SpeakerFailed {
                    speaker: "Speakers".to_owned()
                },
                NoticeMessage::SpeakerFailed {
                    speaker: "Headphones".to_owned()
                },
            ],
            "the failures, and no Start notice as if the user pressed Start"
        );
    }

    // covers: S153
    #[test]
    fn notices_can_be_dismissed_one_by_one_or_all_at_once() {
        let mut adapter = adapter();
        turn_on(&mut adapter, HEADPHONES);
        adapter
            .audio_mut()
            .fail_output(SPEAKERS, Some(BackendError::UnsupportedFormat));
        turn_on(&mut adapter, SPEAKERS);
        adapter.audio_mut().disconnect_output(HEADPHONES);
        adapter.poll();
        let notices = adapter.snapshot().notices;
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert!(notices[0].id > notices[1].id, "newest first");
        adapter.dismiss_notice(notices[1].id);
        let left: Vec<u64> = adapter.snapshot().notices.iter().map(|n| n.id).collect();
        assert_eq!(left, [notices[0].id]);
        adapter.dismiss_all_notices();
        assert!(adapter.snapshot().notices.is_empty());
    }

    // covers: S153
    #[test]
    fn a_reposted_notice_replaces_the_old_one_and_moves_to_the_top() {
        let mut adapter = adapter();
        adapter.post(NoticeSubject::Start, NoticeMessage::NoSpeaker);
        adapter.post(NoticeSubject::SettingsFile, NoticeMessage::SettingsNotSaved);
        let old = adapter.snapshot().notices[1].id;
        adapter.post(NoticeSubject::Start, NoticeMessage::CaptureFailed);
        assert_eq!(
            messages(&adapter),
            [
                NoticeMessage::CaptureFailed,
                NoticeMessage::SettingsNotSaved
            ]
        );
        let notices = adapter.snapshot().notices;
        assert!(notices.iter().all(|n| n.id != old), "{notices:?}");
    }

    // covers: S23
    #[test]
    fn the_equalizer_is_quantized_and_reaches_the_capture() {
        let mut adapter = adapter();
        adapter.set_equalizer(EqSettings {
            enabled: true,
            preamp_db: 6.2,
            ..EqSettings::default()
        });
        assert_eq!(adapter.snapshot().equalizer.preamp_db, 6.0);
        turn_on(&mut adapter, SPEAKERS);
        let raised = 0.25 * 10f32.powf(6.0 / 20.0);
        // Past the 10 ms on ramp (S28) and the limiter's 2 ms delay (S26).
        adapter.audio_mut().feed_capture_level(960, 0.25);
        let fed = adapter.audio_mut().feed_capture_level(4, 0.25);
        assert!(fed.iter().all(|s| (s - raised).abs() < 1e-4), "{fed:?}");
    }

    #[test]
    fn a_poll_reports_a_change_only_when_something_happened() {
        let mut adapter = adapter();
        assert!(!adapter.poll());
        adapter.audio_mut().connect_output("tv", "TV");
        assert!(adapter.poll());
        assert!(adapter.snapshot().speaker("lc:tv").is_some());
        assert!(!adapter.poll());
    }

    // covers: S355
    #[test]
    fn sources_are_listed_again_every_few_polls_and_on_refresh() {
        let mut adapter = adapter();
        adapter.audio_mut().add_app(3000, "music.exe");
        let names = |adapter: &AudioAdapter<MockBackend>| -> Vec<String> {
            let sources = adapter.snapshot().sources;
            sources.into_iter().map(|s| s.name).collect()
        };
        let changed: Vec<bool> = (0..SOURCE_POLLS).map(|_| adapter.poll()).collect();
        assert_eq!(changed.iter().filter(|&&c| c).count(), 1, "{changed:?}");
        assert_eq!(names(&adapter), ["All System Audio", "Music", "Player"]);

        adapter.audio_mut().add_app(4000, "video.exe");
        adapter.refresh_devices();
        assert_eq!(
            names(&adapter),
            ["All System Audio", "Music", "Player", "Video"]
        );
    }

    // covers: S355
    #[test]
    fn an_input_device_plugged_in_is_offered_at_the_next_source_poll() {
        let mut adapter = adapter();
        for _ in 0..SOURCE_POLLS {
            adapter.poll();
        }
        adapter
            .audio_mut()
            .connect_input(MIC, "Microphone (USB Audio)", "USB");
        let offered = |adapter: &AudioAdapter<MockBackend>| {
            adapter.snapshot().sources.iter().any(|s| s.id == mic())
        };
        for _ in 1..SOURCE_POLLS {
            adapter.poll();
            assert!(!offered(&adapter));
        }
        assert!(adapter.poll());
        let state = adapter.snapshot();
        let last = state.sources.last().expect("listed");
        assert_eq!(
            (last.id.as_str(), last.name.as_str(), last.kind),
            (mic().as_str(), "Microphone (USB Audio)", SourceKind::Input)
        );
    }

    #[test]
    fn unknown_ids_change_nothing() {
        let mut adapter = adapter();
        let before = adapter.snapshot();
        adapter.set_speaker_enabled("lc:nothing-here", false);
        adapter.set_speaker_enabled("ap:kitchen", true);
        adapter.set_speaker_volume("garbage", 10.0);
        adapter.select_source("app:999999");
        adapter.toggle_zone("zone:9");
        adapter.dismiss_notice(42);
        assert_eq!(adapter.snapshot(), before);
    }

    #[test]
    fn user_actions_decisions_and_notices_are_logged() {
        let dir = test_dir("adapter-actions");
        let log = DebugLog::new(Some(dir.join(FILE_NAME)));
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        audio.connect_output(HEADPHONES, "Headphones");
        audio.add_app(PLAYER_PID, "player.exe");
        audio.set_debug_log(log.clone());
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), log.clone());
        adapter.set_running(true);
        adapter.select_source(&player());
        adapter.set_speaker_enabled(&key(SPEAKERS), true);
        adapter.set_speaker_enabled(&key(SPEAKERS), false);
        assert!(log.flush(TEST_FLUSH));
        assert_in_order(
            &read_messages(&dir.join(FILE_NAME)),
            &[
                "outputs listed: 2",
                "sources listed: All System Audio; Player (player.exe, process 2000)",
                "source chosen: All System Audio (the default)",
                "the user switched streaming on",
                "start (User): All System Audio, 0 speaker(s) on",
                "source chosen: Player (app:2000:player.exe)",
                "start (User): Player, 0 speaker(s) on",
                "starting: capturing the app of process 2000",
                "capture started: process 2000 and its children",
                "the user switched Speakers on",
                "output \"Speakers\" (speakers) switched on",
                "output \"Speakers\" (speakers) started:",
                "the user switched Speakers off",
                "output \"Speakers\" (speakers) switched off",
                "output \"Speakers\" (speakers) stopped: switched off",
                "session stops: no speaker is on",
                "stopping",
                "session ended:",
            ],
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_master_volume_change_is_logged_from_where_it_began_with_its_source() {
        let dir = test_dir("adapter-master-source");
        let log = DebugLog::new(Some(dir.join(FILE_NAME)));
        let mut adapter =
            AudioAdapter::new(MockBackend::empty(), || "09.41".to_owned(), log.clone());
        adapter.restore(Settings {
            master_volume: 47.0,
            ..Settings::default()
        });
        adapter.set_master_volume_by(48.0, MasterSource::Slider);
        adapter.set_master_volume_by(50.0, MasterSource::Slider);
        adapter.settle_master_log(Instant::now());
        adapter.settle_master_log(Instant::now() + MASTER_LOG_SETTLE);
        adapter.set_master_volume_by(53.0, MasterSource::Remote);
        adapter.settle_master_log(Instant::now() + MASTER_LOG_SETTLE);
        assert!(log.flush(TEST_FLUSH));
        let messages = read_messages(&dir.join(FILE_NAME));
        assert_in_order(
            &messages,
            &[
                "-> 47 (restore)",
                "master volume 47 -> 50 (slider)",
                "master volume 50 -> 53 (remote)",
            ],
        );
        let drags = messages.iter().filter(|m| m.contains("(slider)")).count();
        assert_eq!(drags, 1, "a drag logs once, when it settles");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_streaming_stop_names_what_switched_it_off() {
        let dir = test_dir("adapter-stop-source");
        let log = DebugLog::new(Some(dir.join(FILE_NAME)));
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), log.clone());
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_running_by(false, PowerControl::TrayMenu);
        adapter.set_running(true);
        adapter.set_running_by(false, PowerControl::Switch);
        adapter.set_running(true);
        adapter.shut_down();
        assert!(log.flush(TEST_FLUSH));
        assert_in_order(
            &read_messages(&dir.join(FILE_NAME)),
            &[
                "session stops: the tray menu turned streaming off",
                "session stops: the power switch turned streaming off",
                "session stops: AudioSync quits",
            ],
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    const TV: &str = "tv";
    const CABLE: &str = "cable";

    /// The double-audio notices showing.
    fn heard_twice(adapter: &AudioAdapter<MockBackend>) -> Vec<NoticeMessage> {
        adapter
            .snapshot()
            .notices
            .into_iter()
            .filter(|notice| matches!(notice.message, NoticeMessage::HeardTwice { .. }))
            .map(|notice| notice.message)
            .collect()
    }

    /// The double-audio notice for `source` (`None` for the whole system),
    /// naming the outputs to mute and the ones AudioSync plays to as well.
    fn twice(source: Option<&str>, mute: &[&str], shared: &[&str]) -> NoticeMessage {
        let names = |list: &[&str]| list.iter().map(|name| (*name).to_owned()).collect();
        NoticeMessage::HeardTwice {
            source: source.map(|name| SourceName::Named(name.to_owned())),
            mute: names(mute),
            shared: names(shared),
            default_output: None,
            silent_output: crate::ui_model::SilentOutput::None,
        }
    }

    /// The ID of the double-audio notice showing.
    fn heard_twice_id(adapter: &AudioAdapter<MockBackend>) -> Option<u64> {
        adapter
            .snapshot()
            .notices
            .into_iter()
            .find(|notice| matches!(notice.message, NoticeMessage::HeardTwice { .. }))
            .map(|notice| notice.id)
    }

    /// Runs the double-audio check now and takes in what it reports.
    fn check_routing(adapter: &mut AudioAdapter<MockBackend>) {
        adapter.audio_mut().check_routing_now();
        adapter.poll();
    }

    /// The adapter of [`adapter`] with a TV and a virtual cable connected,
    /// streaming the player to the speakers while it plays on the TV.
    fn player_on_the_tv() -> AudioAdapter<MockBackend> {
        let mut adapter = adapter();
        let audio = adapter.audio_mut();
        audio.connect_output_as(TV, "TV", OutputKind::Hdmi);
        audio.connect_output_as(CABLE, "Cable Input", OutputKind::Virtual);
        audio.play_on(PLAYER_PID, TV);
        adapter.refresh_devices();
        adapter.select_source(&player());
        turn_on(&mut adapter, SPEAKERS);
        assert!(adapter.snapshot().running);
        adapter
    }

    /// The adapter of [`adapter`] with the default-output seam faked on a
    /// PC that has real outputs only, so nothing can be moved off them.
    fn adapter_with_no_spare_output() -> AudioAdapter<MockBackend> {
        use crate::audio::default_output::tests as switch_fakes;
        let mut adapter = adapter();
        let calls = switch_fakes::Calls::default();
        let mut fake = switch_fakes::Fake::new(&calls);
        fake.endpoints
            .retain(|candidate| candidate.kind != OutputKind::Virtual);
        let store = switch_fakes::Store::new(&calls);
        let audio = adapter.audio_mut();
        audio.set_default_switch(Box::new(fake), Box::new(store));
        audio.connect_output_as(TV, "TV", OutputKind::Hdmi);
        audio.set_default_output(TV);
        adapter
    }

    // covers: VC36
    #[test]
    fn an_added_silent_output_is_listed_and_takes_the_default_at_once() {
        use crate::audio::default_output::tests as switch_fakes;
        use crate::audio::outputs::DeviceTraits;
        use crate::audio::silent_output::tests as silent_fakes;
        use crate::audio::test_cells::SyncRefCell;
        let mut adapter = adapter();
        let calls = switch_fakes::Calls::default();
        let fake =
            switch_fakes::Shared(Arc::new(SyncRefCell::new(switch_fakes::Fake::new(&calls))));
        let mut cable = fake.0.borrow_mut().endpoints.pop().expect("the cable");
        cable.vb_cable = true;
        let store = switch_fakes::Store::new(&calls);
        let audio = adapter.audio_mut();
        audio.set_default_switch(Box::new(fake.clone()), Box::new(store));
        audio.connect_output_as(TV, "TV", OutputKind::Hdmi);
        audio.set_default_output(TV);
        adapter.silent_output =
            SilentInstall::pinned(Arc::new(silent_fakes::fake()), silent_fakes::stand_in_pin());
        adapter.refresh_devices();
        adapter.select_source("system");
        turn_on(&mut adapter, SPEAKERS);
        assert_eq!(heard_twice(&adapter).len(), 1);

        adapter.add_silent_output();
        fake.0.borrow_mut().endpoints.push(cable);
        let audio = adapter.audio_mut();
        audio.connect_output_as(CABLE, "CABLE Input", OutputKind::Virtual);
        audio.set_output_traits(
            CABLE,
            DeviceTraits {
                vb_cable: true,
                ..DeviceTraits::default()
            },
        );
        audio.connect_input(MIC, "Microphone (USB Audio)", "USB");
        let offered = |adapter: &AudioAdapter<MockBackend>| {
            adapter.snapshot().sources.iter().any(|s| s.id == mic())
        };
        while adapter.silent_output.running() {
            adapter.follow_silent_output();
        }
        assert!(offered(&adapter), "listed again");
        adapter.poll();
        assert_eq!(
            fake.0.borrow().console.as_deref(),
            Some(switch_fakes::CABLE)
        );
    }

    // covers: S382, S470
    #[test]
    fn with_no_spare_output_an_app_heard_from_the_default_output_is_named() {
        let mut adapter = adapter_with_no_spare_output();
        adapter.audio_mut().play_on(PLAYER_PID, TV);
        adapter.refresh_devices();
        adapter.select_source(&player());
        turn_on(&mut adapter, SPEAKERS);
        assert_eq!(heard_twice(&adapter), [twice(Some("Player"), &["TV"], &[])]);
    }

    // covers: S382, S470
    #[test]
    fn with_no_spare_output_the_whole_system_heard_from_the_default_output_is_reported() {
        let mut adapter = adapter_with_no_spare_output();
        adapter.refresh_devices();
        adapter.select_source("system");
        turn_on(&mut adapter, SPEAKERS);
        // The TV is the default output, which the guide words as such.
        let expected = NoticeMessage::HeardTwice {
            source: None,
            mute: vec!["TV".to_owned()],
            shared: vec![],
            default_output: Some("TV".to_owned()),
            silent_output: crate::ui_model::SilentOutput::None,
        };
        assert_eq!(heard_twice(&adapter), [expected]);
    }

    // covers: S382
    #[test]
    fn the_double_audio_notice_names_a_renamed_output_by_its_new_name() {
        let mut adapter = adapter();
        let audio = adapter.audio_mut();
        audio.connect_output_as(TV, "TV", OutputKind::Hdmi);
        audio.connect_output_as(CABLE, "Cable Input", OutputKind::Virtual);
        audio.play_on(PLAYER_PID, TV);
        adapter.refresh_devices();
        adapter.rename_speaker(&key(TV), "Living Room TV");
        adapter.select_source(&player());
        turn_on(&mut adapter, SPEAKERS);
        assert_eq!(
            heard_twice(&adapter),
            [twice(Some("Player"), &["Living Room TV"], &[])]
        );
    }

    // covers: S382
    #[test]
    fn hearing_the_app_twice_raises_one_notice_that_follows_the_routing() {
        let mut adapter = player_on_the_tv();
        assert_eq!(heard_twice(&adapter), [twice(Some("Player"), &["TV"], &[])]);
        assert_eq!(
            adapter.snapshot().notices[0].subject,
            "DoubleAudio",
            "one subject"
        );
        // It plays on the speakers as well, which AudioSync plays to: the
        // TV can be muted, the speakers can't.
        adapter.audio_mut().play_on(PLAYER_PID, SPEAKERS);
        check_routing(&mut adapter);
        assert_eq!(
            heard_twice(&adapter),
            [twice(Some("Player"), &["TV"], &["Speakers"])]
        );
        // Moved in the volume mixer to a virtual cable nobody listens to, it
        // is heard once again after a few checks.
        adapter.audio_mut().pause_on(PLAYER_PID, SPEAKERS);
        adapter.audio_mut().move_session(PLAYER_PID, TV, CABLE);
        check_routing(&mut adapter);
        assert_eq!(heard_twice(&adapter).len(), 1, "held a few checks");
        for _ in 0..HOLD_CHECKS {
            check_routing(&mut adapter);
        }
        assert!(heard_twice(&adapter).is_empty());
    }

    // covers: S382
    #[test]
    fn the_double_audio_notice_clears_when_the_output_is_muted() {
        let mut adapter = player_on_the_tv();
        adapter.audio_mut().mute_output(TV, true);
        check_routing(&mut adapter);
        assert!(heard_twice(&adapter).is_empty());
        adapter.audio_mut().mute_output(TV, false);
        check_routing(&mut adapter);
        assert_eq!(heard_twice(&adapter), [twice(Some("Player"), &["TV"], &[])]);
    }

    // covers: S382
    #[test]
    fn the_double_audio_notice_clears_when_streaming_stops() {
        let mut adapter = player_on_the_tv();
        adapter.set_running(false);
        adapter.poll();
        assert!(!adapter.snapshot().running);
        assert!(heard_twice(&adapter).is_empty());
    }

    // covers: S382
    #[test]
    fn the_double_audio_notice_follows_a_new_source() {
        let mut adapter = player_on_the_tv();
        adapter.audio_mut().add_app(3000, "video.exe");
        adapter.refresh_devices();
        adapter.select_source("app:3000:video.exe");
        assert!(adapter.snapshot().running);
        assert!(
            heard_twice(&adapter).is_empty(),
            "the new app plays nowhere yet"
        );
        // The whole system takes in the player on the TV too.
        adapter.select_source(SYSTEM_KEY);
        assert_eq!(heard_twice(&adapter), [twice(None, &["TV"], &[])]);
    }

    // covers: S382
    #[test]
    fn the_whole_system_notice_names_the_default_output() {
        let mut adapter = player_on_the_tv();
        adapter.audio_mut().set_default_output(SPEAKERS);
        adapter.select_source(SYSTEM_KEY);
        // The speakers count as the default output, the TV because the
        // player plays there: the guide words each its own way.
        let expected = NoticeMessage::HeardTwice {
            source: None,
            mute: vec!["TV".to_owned()],
            shared: vec!["Speakers".to_owned()],
            default_output: Some("Speakers".to_owned()),
            silent_output: crate::ui_model::SilentOutput::None,
        };
        assert_eq!(heard_twice(&adapter), [expected]);
    }

    // covers: S382
    #[test]
    fn a_dismissed_double_audio_notice_comes_back_only_when_the_routing_changes() {
        let mut adapter = player_on_the_tv();
        let id = adapter.snapshot().notices[0].id;
        adapter.dismiss_notice(id);
        check_routing(&mut adapter);
        assert!(heard_twice(&adapter).is_empty(), "nothing changed");
        adapter.audio_mut().play_on(PLAYER_PID, SPEAKERS);
        check_routing(&mut adapter);
        assert_eq!(
            heard_twice(&adapter),
            [twice(Some("Player"), &["TV"], &["Speakers"])]
        );
    }

    // covers: S382
    #[test]
    fn turning_on_an_output_the_notice_names_changes_it_in_place() {
        let mut adapter = player_on_the_tv();
        let id = heard_twice_id(&adapter);
        turn_on(&mut adapter, TV);
        check_routing(&mut adapter);
        assert_eq!(heard_twice_id(&adapter), id, "not posted again");
        assert_eq!(heard_twice(&adapter), [twice(Some("Player"), &[], &["TV"])]);
        // Dismissed, it stays away while the output goes off and on again.
        adapter.dismiss_notice(id.unwrap());
        adapter.set_speaker_enabled(&key(TV), false);
        check_routing(&mut adapter);
        turn_on(&mut adapter, TV);
        check_routing(&mut adapter);
        assert!(heard_twice(&adapter).is_empty());
    }

    // covers: S382
    #[test]
    fn a_dismissed_double_audio_notice_stays_away_until_the_app_quits() {
        const BUDS: &str = "buds";
        let mut adapter = player_on_the_tv();
        adapter.set_when_source_quits(WhenSourceQuits::Stop);
        adapter.dismiss_notice(heard_twice_id(&adapter).unwrap());
        // Streaming off and on again.
        adapter.set_running(false);
        adapter.poll();
        adapter.set_running(true);
        assert!(adapter.snapshot().running);
        assert!(heard_twice(&adapter).is_empty(), "after a restart");
        // Every speaker off, then on again.
        adapter.set_speaker_enabled(&key(SPEAKERS), false);
        adapter.poll();
        assert!(!adapter.snapshot().running);
        turn_on(&mut adapter, SPEAKERS);
        assert!(heard_twice(&adapter).is_empty(), "after the speakers");
        // Another output: a notice that names it.
        adapter
            .audio_mut()
            .connect_output_as(BUDS, "Buds", OutputKind::Bluetooth);
        adapter.audio_mut().play_on(PLAYER_PID, BUDS);
        check_routing(&mut adapter);
        assert_eq!(
            heard_twice(&adapter),
            [twice(Some("Player"), &["Buds", "TV"], &[])]
        );
        // Dismissed, it stays away while that output drops out for a moment.
        adapter.dismiss_all_notices();
        adapter.audio_mut().disconnect_output(BUDS);
        check_routing(&mut adapter);
        adapter
            .audio_mut()
            .connect_output_as(BUDS, "Buds", OutputKind::Bluetooth);
        check_routing(&mut adapter);
        assert!(heard_twice(&adapter).is_empty(), "after the drop-out");
        // The app quits and starts again: a notice about the new one.
        adapter.audio_mut().quit_app(PLAYER_PID);
        adapter.poll();
        assert!(!adapter.snapshot().running);
        adapter.audio_mut().add_app(2100, "player.exe");
        adapter.audio_mut().play_on(2100, TV);
        adapter.set_running(true);
        assert!(adapter.snapshot().running);
        assert_eq!(heard_twice(&adapter), [twice(Some("Player"), &["TV"], &[])]);
    }

    fn waiting(adapter: &AudioAdapter<MockBackend>) -> Vec<NoticeMessage> {
        messages(adapter)
            .into_iter()
            .filter(|message| matches!(message, NoticeMessage::WaitingForAudio { .. }))
            .collect()
    }

    fn waiting_for_player() -> Vec<NoticeMessage> {
        vec![NoticeMessage::WaitingForAudio {
            app: Some("Player".to_owned()),
        }]
    }

    /// The player streaming to the speakers, nothing captured yet.
    fn streaming_the_player() -> AudioAdapter<MockBackend> {
        let mut adapter = adapter();
        adapter.select_source(&player());
        turn_on(&mut adapter, SPEAKERS);
        assert!(adapter.snapshot().running);
        adapter
    }

    /// Runs the session's next check for sound and takes in what it reports.
    fn check_audio(adapter: &mut AudioAdapter<MockBackend>) {
        adapter.audio_mut().check_audio_now();
        adapter.poll();
    }

    // covers: S350
    #[test]
    fn a_session_that_hears_only_silence_posts_the_waiting_notice_naming_the_app() {
        let mut adapter = streaming_the_player();
        adapter.poll();
        assert!(waiting(&adapter).is_empty(), "not before the first check");
        adapter.audio_mut().feed_capture(480);
        check_audio(&mut adapter);
        assert_eq!(waiting(&adapter), waiting_for_player());
        assert_eq!(adapter.snapshot().notices[0].subject, "Capture");
    }

    // covers: S350
    #[test]
    fn the_waiting_notice_names_no_app_for_the_whole_system() {
        let mut adapter = adapter();
        adapter.select_source(SYSTEM_KEY);
        turn_on(&mut adapter, SPEAKERS);
        check_audio(&mut adapter);
        assert_eq!(
            waiting(&adapter),
            [NoticeMessage::WaitingForAudio { app: None }]
        );
    }

    // covers: S350
    #[test]
    fn sound_arriving_clears_the_waiting_notice_and_ends_the_checks() {
        let mut adapter = streaming_the_player();
        check_audio(&mut adapter);
        assert_eq!(waiting(&adapter), waiting_for_player());
        adapter.audio_mut().feed_capture_level(480, 0.25);
        check_audio(&mut adapter);
        assert!(waiting(&adapter).is_empty());
        check_audio(&mut adapter);
        assert!(waiting(&adapter).is_empty(), "no check after the sound");
    }

    // covers: S350
    #[test]
    fn a_dismissed_waiting_notice_stays_away_while_the_session_still_waits() {
        let mut adapter = streaming_the_player();
        check_audio(&mut adapter);
        let id = adapter
            .snapshot()
            .notices
            .iter()
            .find(|notice| matches!(notice.message, NoticeMessage::WaitingForAudio { .. }))
            .map(|notice| notice.id)
            .expect("the waiting notice");
        adapter.dismiss_notice(id);
        check_audio(&mut adapter);
        check_audio(&mut adapter);
        assert!(waiting(&adapter).is_empty());
    }

    // covers: S350, S329
    #[test]
    fn an_input_device_away_while_streaming_gets_no_waiting_notice() {
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Microphone (USB Audio)", "USB");
        adapter.refresh_sources();
        turn_on(&mut adapter, SPEAKERS);
        adapter.select_source(&mic());
        adapter.set_running(true);
        adapter.audio.disconnect_input(MIC);
        for _ in 0..10 {
            adapter.poll();
        }
        check_audio(&mut adapter);
        assert!(adapter.snapshot().running);
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::InputNotConnected {
                source: "Microphone (USB Audio)".to_owned()
            }]
        );
    }

    // covers: S350, S329
    #[test]
    fn a_capture_waiting_for_its_reopen_gets_no_waiting_notice() {
        let mut adapter = streaming_the_player();
        adapter.audio_mut().fail_capture(BackendError::DeviceGone);
        adapter.poll();
        check_audio(&mut adapter);
        assert!(adapter.snapshot().running);
        assert!(waiting(&adapter).is_empty());
    }

    // covers: S350, S329
    #[test]
    fn a_waiting_notice_showing_clears_when_the_capture_closes_for_its_reopen() {
        let mut adapter = streaming_the_player();
        check_audio(&mut adapter);
        assert_eq!(waiting(&adapter), waiting_for_player());
        adapter.audio_mut().fail_capture(BackendError::DeviceGone);
        adapter.poll();
        check_audio(&mut adapter);
        assert!(adapter.snapshot().running);
        assert!(waiting(&adapter).is_empty());
    }

    // covers: S350
    #[test]
    fn streaming_stopping_clears_the_waiting_notice_and_a_new_session_posts_it_again() {
        let mut adapter = streaming_the_player();
        check_audio(&mut adapter);
        assert_eq!(waiting(&adapter), waiting_for_player());
        adapter.set_running(false);
        adapter.poll();
        assert!(!adapter.snapshot().running);
        assert!(waiting(&adapter).is_empty());
        adapter.set_running(true);
        check_audio(&mut adapter);
        assert_eq!(waiting(&adapter), waiting_for_player());
    }

    const PASSWORD_TXT: &[&str] = &[
        "txtvers=1",
        "ch=2",
        "cn=0,1",
        "et=0",
        "sr=44100",
        "ss=16",
        "tp=UDP",
        "pw=true",
    ];

    /// [`adapter`] with an AirPlay sender that lists Kitchen, which can
    /// play, and Study, which asks for a password.
    fn airplay_adapter() -> (AudioAdapter<MockBackend>, FakeAirPlay, Device, Device) {
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        audio.connect_output(HEADPHONES, "Headphones");
        audio.add_app(PLAYER_PID, "player.exe");
        let fake = FakeAirPlay::new();
        audio.set_airplay(fake.link(), None);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let study = device(2, "Study", PASSWORD_TXT);
        fake.appear(&kitchen);
        fake.appear(&study);
        let adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        (adapter, fake, kitchen, study)
    }

    /// The UI's ID of an AirPlay speaker.
    fn ap(device: &Device) -> String {
        format!("ap:{}", id_of(device))
    }

    fn local_delay(adapter: &AudioAdapter<MockBackend>, endpoint_id: &str) -> i64 {
        adapter
            .audio
            .playing_params(endpoint_id)
            .expect("it plays")
            .delay_frames
    }

    // covers: P243, P244
    #[test]
    fn an_airplay_row_shows_its_records_kind_follows_a_change_and_keeps_it_in_a_zone() {
        let (mut adapter, fake, kitchen, _study) = airplay_adapter();
        adapter.poll();
        let id = ap(&kitchen);
        let product = |adapter: &AudioAdapter<MockBackend>| {
            adapter.snapshot().speaker(&id).expect("listed").product
        };
        assert_eq!(
            product(&adapter),
            ProductKind::Unknown,
            "no model, no features"
        );

        fn with(extra: &[&'static str]) -> Vec<&'static str> {
            OPEN_TXT.iter().chain(extra).copied().collect()
        }
        let tv = device(1, "Kitchen", &with(&["am=Speaker1,1", "ft=0x80"]));
        fake.change(&tv);
        adapter.poll();
        assert_eq!(product(&adapter), ProductKind::Tv);
        let names: Vec<String> = adapter
            .snapshot()
            .layout()
            .1
            .iter()
            .map(|s| s.name.clone())
            .collect();
        assert_eq!(names, ["Headphones", "Kitchen", "Speakers", "Study"]);

        let homepod = device(1, "Kitchen", &with(&["am=AudioAccessory5,1"]));
        fake.change(&homepod);
        adapter.poll();
        assert_eq!(product(&adapter), ProductKind::Speaker);
        fake.change(&tv);
        adapter.poll();

        adapter.new_zone_with(&id, "Living");
        fake.gone(&tv);
        adapter.poll();
        let state = adapter.snapshot();
        let absent = state.absent_member(&id).expect("out of view");
        assert_eq!(absent.product, ProductKind::Tv, "its last glyph");
        assert_eq!(
            adapter.zone_member_products(),
            BTreeMap::from([(id.clone(), ProductKind::Tv)]),
            "kept for a relaunch"
        );
    }

    // covers: S222
    #[test]
    fn an_airplay_receiver_that_appears_becomes_a_connected_speaker_row() {
        let (mut adapter, fake, kitchen, study) = airplay_adapter();
        let state = adapter.snapshot();
        let row = state.speaker(&ap(&kitchen)).expect("Kitchen is listed");
        assert_eq!(row.name, "Kitchen");
        assert_eq!(row.kind, SpeakerKind::AirPlay);
        assert_eq!(row.delay_ms, None, "AirPlay rows have no sync delay");
        assert_eq!(row.availability, Availability::Open);
        assert!(!row.enabled);
        assert_eq!(
            state.speaker(&ap(&study)).unwrap().availability,
            Availability::NeedsCode
        );
        let (this_pc, connected) = state.layout();
        assert!(this_pc.is_empty());
        let names: Vec<&str> = connected.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Headphones", "Kitchen", "Speakers", "Study"]);

        let bedroom = device(3, "Bedroom", OPEN_TXT);
        fake.appear(&bedroom);
        assert!(adapter.poll(), "the snapshot changed");
        assert!(adapter.snapshot().speaker(&ap(&bedroom)).is_some());
        fake.gone(&bedroom);
        assert!(adapter.poll());
        assert!(adapter.snapshot().speaker(&ap(&bedroom)).is_none());
    }

    // covers: S392
    #[test]
    fn a_gone_airplay_speaker_keeps_its_name_while_it_asks_for_a_pin() {
        let (mut adapter, fake, loft) = airplay2_adapter(true);
        adapter.set_speaker_enabled(&ap(&loft), true);
        fake.pairing(&loft, PairingEvent::PinRequested);
        adapter.poll();
        assert!(adapter.snapshot().pin_prompt.is_some());
        fake.gone(&loft);
        adapter.poll();
        let names = &adapter.airplay_names;
        assert_eq!(
            names.get(&id_of(&loft)).map(String::as_str),
            Some(loft.name.as_str()),
            "{names:?}"
        );
    }

    // covers: S392
    #[test]
    fn a_gone_airplay_speaker_keeps_its_name_only_while_settings_or_a_zone_name_it() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        let bedroom = device(3, "Bedroom", OPEN_TXT);
        let den = device(4, "Den", OPEN_TXT);
        fake.appear(&bedroom);
        fake.appear(&den);
        adapter.poll();
        adapter.set_speaker_volume(&ap(&kitchen), 30.0);
        adapter.set_speaker_enabled(&ap(&den), true);
        adapter.new_zone("Downstairs").unwrap();
        adapter.set_speaker_enabled(&ap(&den), false);
        adapter.poll();
        for gone in [&kitchen, &bedroom, &den] {
            fake.gone(gone);
        }
        adapter.poll();
        let names = &adapter.airplay_names;
        assert!(!names.contains_key(&id_of(&bedroom)), "{names:?}");
        assert_eq!(
            names.get(&id_of(&kitchen)).map(String::as_str),
            Some("Kitchen")
        );
        assert_eq!(names.get(&id_of(&den)).map(String::as_str), Some("Den"));
    }

    // covers: S176
    #[test]
    fn turning_an_airplay_speaker_on_and_off_lines_local_outputs_up_and_back() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        adapter.set_speaker_delay(&key(SPEAKERS), 150.0);
        assert!(adapter.snapshot().running);
        assert_eq!(local_delay(&adapter, SPEAKERS), 7_200, "150 ms after");
        fake.take_calls();

        adapter.set_speaker_enabled(&ap(&kitchen), true);
        assert!(adapter.snapshot().speaker(&ap(&kitchen)).unwrap().enabled);
        assert!(matches!(
            fake.take_calls()[..],
            [Call::Latency(8_820), Call::Add { .. }]
        ));
        assert_eq!(local_delay(&adapter, SPEAKERS), 91_200, "L + 150 ms");

        adapter.set_speaker_enabled(&ap(&kitchen), false);
        assert_eq!(
            local_delay(&adapter, SPEAKERS),
            7_200,
            "its own delay again"
        );
        assert!(adapter.snapshot().running, "Speakers is still on");
    }

    // covers: S162
    #[test]
    fn an_airplay_speaker_alone_starts_and_stops_streaming() {
        let (mut adapter, _fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        assert!(adapter.snapshot().running, "one AirPlay speaker is enough");
        assert!(playing(&adapter).is_empty());
        adapter.set_speaker_enabled(&ap(&kitchen), false);
        assert!(!adapter.snapshot().running, "nothing is on anymore");
    }

    // covers: S118
    #[test]
    fn turning_the_last_speaker_off_leaves_every_airplay_speaker_deselected() {
        let (mut adapter, fake, kitchen, study) = airplay_adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        adapter.set_speaker_enabled(&key(SPEAKERS), false);
        fake.take_calls();
        adapter.set_speaker_enabled(&ap(&kitchen), false);
        let state = adapter.snapshot();
        assert!(!state.running);
        for id in [ap(&kitchen), ap(&study)] {
            assert!(!state.speaker(&id).expect("listed").enabled, "{id}");
        }
        assert!(adapter.audio.enabled_airplay().is_empty());
        let calls = fake.take_calls();
        assert!(calls.contains(&Call::Remove(id_of(&kitchen))), "{calls:?}");
        assert!(
            !calls.iter().any(|call| matches!(call, Call::Add { .. })),
            "{calls:?}"
        );
    }

    /// `airplay_adapter()` with an Apple TV that asks for a PIN listed too.
    fn apple_tv_adapter() -> (AudioAdapter<MockBackend>, FakeAirPlay, Device) {
        let (mut adapter, fake, _, _) = airplay_adapter();
        let tv = device(6, "Den TV", APPLE_TV_TXT);
        fake.appear(&tv);
        adapter.poll();
        fake.take_calls();
        (adapter, fake, tv)
    }

    // covers: S228
    #[test]
    fn the_pin_prompt_names_a_renamed_apple_tv_by_its_new_name() {
        let (mut adapter, fake, tv) = apple_tv_adapter();
        let id = ap(&tv);
        adapter.rename_speaker(&id, "Den");
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&tv, PairingEvent::PinRequested);
        adapter.poll();
        assert_eq!(adapter.snapshot().pin_prompt.unwrap().name, "Den");
    }

    // covers: S223
    #[test]
    fn switching_on_an_apple_tv_pairs_it_and_then_it_streams() {
        let (mut adapter, fake, tv) = apple_tv_adapter();
        let id = ap(&tv);
        assert_eq!(
            adapter.snapshot().speaker(&id).unwrap().availability,
            Availability::NeedsCode
        );
        adapter.set_speaker_enabled(&id, true);
        assert_eq!(fake.take_calls(), [Call::StartPairing(id_of(&tv))]);
        let state = adapter.snapshot();
        assert!(!state.running, "nothing streams while it pairs");
        assert_eq!(state.pin_prompt, None, "no prompt until the PIN shows");
        assert_eq!(
            state.speaker(&id).unwrap().availability,
            Availability::Pairing
        );

        fake.pairing(&tv, PairingEvent::PinRequested);
        assert!(adapter.poll());
        assert_eq!(
            adapter.snapshot().pin_prompt,
            Some(PinPrompt {
                speaker_id: id.clone(),
                name: "Den TV".to_owned(),
                phase: PinPhase::Ready,
                wrong_pin: false,
            })
        );
        adapter.submit_pin(&id, "4821");
        assert_eq!(
            fake.take_calls(),
            [Call::SubmitPin(id_of(&tv), "4821".to_owned())]
        );
        assert_eq!(
            adapter.snapshot().pin_prompt.unwrap().phase,
            PinPhase::Checking
        );

        fake.pairing(
            &tv,
            PairingEvent::Paired(credentials("0123456789ABCDEF", 0x11)),
        );
        assert!(adapter.poll());
        let state = adapter.snapshot();
        assert_eq!(state.pin_prompt, None);
        let row = state.speaker(&id).unwrap();
        assert!(row.enabled && row.paired);
        assert_eq!(row.availability, Availability::Open);
        assert!(state.running, "paired and on: streaming starts");
        assert!(
            fake.take_calls().contains(&Call::Credentials(
                id_of(&tv),
                "0123456789ABCDEF".to_owned()
            )),
            "it joins with its credentials"
        );

        adapter.forget_pairing(&id);
        let state = adapter.snapshot();
        let row = state.speaker(&id).unwrap();
        assert!(!row.enabled && !row.paired);
        assert_eq!(row.availability, Availability::NeedsCode);
        assert!(!state.running, "nothing else is on");
        assert!(
            fake.take_calls()
                .ends_with(&[Call::Remove(id_of(&tv)), Call::Latency(4_410)])
        );
    }

    // covers: S223
    #[test]
    fn a_second_apple_tv_waits_to_pair_while_the_first_has_the_prompt() {
        let (mut adapter, fake, first) = apple_tv_adapter();
        let second = device(7, "Living Room TV", APPLE_TV_TXT);
        fake.appear(&second);
        adapter.poll();
        let (first_id, second_id) = (ap(&first), ap(&second));
        adapter.set_speaker_enabled(&first_id, true);
        fake.pairing(&first, PairingEvent::PinRequested);
        assert!(adapter.poll());
        adapter.set_speaker_enabled(&second_id, true);
        let availability = |adapter: &AudioAdapter<MockBackend>, id: &str| {
            adapter.snapshot().speaker(id).unwrap().availability
        };
        assert_eq!(availability(&adapter, &first_id), Availability::Pairing);
        assert_eq!(
            availability(&adapter, &second_id),
            Availability::WaitingToPair,
            "the PIN dialog belongs to the first Apple TV"
        );

        adapter.cancel_pairing(&first_id);
        fake.pairing(&second, PairingEvent::PinRequested);
        adapter.poll();
        assert_eq!(
            adapter
                .snapshot()
                .pin_prompt
                .map(|prompt| prompt.speaker_id),
            Some(second_id.clone())
        );
        assert_eq!(availability(&adapter, &second_id), Availability::Pairing);
    }

    // covers: S223
    #[test]
    fn a_wrong_pin_keeps_the_prompt_and_cancel_leaves_the_speaker_off() {
        let (mut adapter, fake, tv) = apple_tv_adapter();
        let id = ap(&tv);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&tv, PairingEvent::PinRequested);
        adapter.poll();
        adapter.submit_pin(&id, "1111");
        fake.take_calls();
        fake.pairing(
            &tv,
            PairingEvent::Failed {
                error: SessionError::new(ErrorKind::PairingFailed),
                wrong_pin: true,
            },
        );
        adapter.poll();
        assert_eq!(fake.take_calls(), [Call::StartPairing(id_of(&tv))]);
        let prompt = adapter.snapshot().pin_prompt.expect("the prompt stays");
        assert!(prompt.wrong_pin);
        assert_eq!(prompt.phase, PinPhase::Starting);
        assert!(messages(&adapter).is_empty(), "no notice for a wrong PIN");

        adapter.cancel_pairing(&id);
        assert_eq!(fake.take_calls(), [Call::CancelPairing(id_of(&tv))]);
        let state = adapter.snapshot();
        assert_eq!(state.pin_prompt, None);
        assert!(!state.speaker(&id).unwrap().enabled);
        assert!(!state.running);
        fake.pairing(&tv, PairingEvent::Stopped);
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "no notice for a cancel");
    }

    /// An adapter whose sender has the AirPlay 2 switch `on` with the AirPlay
    /// 2 flag off (spec S312), with the AirPlay 2 receiver Loft listed.
    fn airplay2_adapter(on: bool) -> (AudioAdapter<MockBackend>, FakeAirPlay, Device) {
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        let fake = FakeAirPlay::new();
        fake.set_airplay2(on);
        audio.set_airplay(fake.link(), None);
        let loft = airplay2_tv(9, "Loft");
        fake.appear(&loft);
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        adapter.airplay2_auto = false;
        adapter.poll();
        fake.take_calls();
        (adapter, fake, loft)
    }

    // covers: S223
    #[test]
    fn an_airplay2_speaker_asks_for_a_pin_and_plays_once_paired() {
        use crate::audio::pairings::tests::homekit;

        let (mut adapter, fake, loft) = airplay2_adapter(true);
        let id = ap(&loft);
        let row = adapter.snapshot().speaker(&id).unwrap().clone();
        assert_eq!(row.kind, SpeakerKind::AirPlay2);
        assert_eq!(row.availability, Availability::NeedsCode);
        adapter.set_speaker_enabled(&id, true);
        assert_eq!(fake.take_calls(), [Call::StartPairing(id_of(&loft))]);
        fake.pairing(&loft, PairingEvent::PinRequested);
        adapter.poll();
        assert_eq!(
            adapter.snapshot().pin_prompt.unwrap().phase,
            PinPhase::Ready
        );

        // A wrong PIN: the prompt stays and a new pairing starts.
        adapter.submit_pin(&id, "1111");
        fake.take_calls();
        fake.pairing(
            &loft,
            PairingEvent::Failed {
                error: SessionError::new(ErrorKind::PairingFailed),
                wrong_pin: true,
            },
        );
        adapter.poll();
        assert_eq!(fake.take_calls(), [Call::StartPairing(id_of(&loft))]);
        assert!(adapter.snapshot().pin_prompt.unwrap().wrong_pin);
        assert!(messages(&adapter).is_empty(), "no notice for a wrong PIN");

        fake.pairing(&loft, PairingEvent::PinRequested);
        adapter.poll();
        adapter.submit_pin(&id, "4821");
        assert_eq!(
            fake.take_calls(),
            [Call::SubmitPin(id_of(&loft), "4821".to_owned())]
        );
        fake.pairing(&loft, PairingEvent::HomeKitPaired(homekit(0x33)));
        assert!(adapter.poll());
        let state = adapter.snapshot();
        assert_eq!(state.pin_prompt, None);
        let row = state.speaker(&id).unwrap();
        assert!(row.enabled && row.paired);
        assert_eq!(row.availability, Availability::Open);
        assert!(state.running, "paired and on: streaming starts");
        assert!(
            fake.take_calls().contains(&Call::HomeKit(id_of(&loft))),
            "it joins with its AirPlay 2 credentials"
        );
    }

    // covers: S223, P182
    #[test]
    fn a_speaker_that_asks_for_a_code_every_time_never_auto_connects() {
        let (mut adapter, fake, loft) = airplay2_adapter(true);
        let den = airplay2_every_time_tv(10, "Den");
        fake.appear(&den);
        adapter.poll();
        let id = ap(&den);
        let state = adapter.snapshot();
        let row = state.speaker(&id).unwrap();
        assert!(row.code_every_time && !row.enabled);
        assert!(
            !state.speaker(&ap(&loft)).unwrap().code_every_time,
            "Loft asks once"
        );
        adapter.set_auto_connect(&id, true);
        fake.take_calls();

        // It drops out of view and comes back.
        fake.gone(&den);
        adapter.poll();
        fake.appear(&den);
        adapter.poll();
        // Saved as on from the last run, it is restored before it is listed.
        fake.gone(&den);
        adapter.poll();
        adapter
            .audio_mut()
            .set_airplay_enabled(&id_of(&den), true)
            .expect("not listed yet");
        fake.appear(&den);
        adapter.poll();
        let state = adapter.snapshot();
        let row = state.speaker(&id).unwrap();
        assert!(row.code_every_time && row.auto_connect);
        assert!(!row.enabled, "it waits for the user");
        assert!(!state.running);
        assert!(
            !fake
                .take_calls()
                .iter()
                .any(|call| matches!(call, Call::StartPairing(_) | Call::Add { .. })),
            "no code is asked for by itself"
        );
        assert!(messages(&adapter).is_empty(), "the row says why it is off");

        adapter.set_speaker_enabled(&id, true);
        assert_eq!(
            fake.take_calls(),
            [Call::StartPairing(id_of(&den))],
            "turned on by hand, it asks for the code"
        );
    }

    /// [`airplay2_adapter`] with Den, which asks for a code every time,
    /// listed and marked for auto-connect.
    fn every_time_adapter() -> (AudioAdapter<MockBackend>, FakeAirPlay, Device) {
        let (mut adapter, fake, _) = airplay2_adapter(true);
        let den = airplay2_every_time_tv(10, "Den");
        fake.appear(&den);
        adapter.poll();
        adapter.set_auto_connect(&ap(&den), true);
        fake.take_calls();
        (adapter, fake, den)
    }

    // covers: S223, P182
    #[test]
    fn an_every_time_speaker_turned_on_by_hand_stays_on_when_it_appears_again() {
        let (mut adapter, fake, den) = every_time_adapter();
        let id = ap(&den);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&den, PairingEvent::PinRequested);
        adapter.poll();
        adapter.submit_pin(&id, "4821");
        fake.pairing(&den, PairingEvent::PairedForSession);
        adapter.poll();
        assert!(adapter.snapshot().speaker(&id).unwrap().enabled);
        assert!(adapter.snapshot().running);

        // Its announcement lapses before it plays, then comes back.
        fake.gone(&den);
        adapter.poll();
        fake.appear(&den);
        adapter.poll();
        let state = adapter.snapshot();
        assert!(state.speaker(&id).unwrap().enabled, "the user turned it on");
        assert!(state.running, "the session the user started goes on");
    }

    // covers: S223, P182
    #[test]
    fn an_every_time_speaker_turned_on_by_hand_goes_off_with_a_notice_when_streaming_stops() {
        let (mut adapter, fake, den) = every_time_adapter();
        let id = ap(&den);
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&den, PairingEvent::PinRequested);
        adapter.poll();
        adapter.submit_pin(&id, "4821");
        fake.pairing(&den, PairingEvent::PairedForSession);
        adapter.poll();
        fake.state(&den, AirPlayState::Playing);
        adapter.poll();
        assert!(adapter.snapshot().speaker(&id).unwrap().enabled);

        adapter.set_running(false);
        adapter.poll();
        adapter.set_running(true);
        adapter.poll();
        fake.take_calls();
        adapter.poll();
        let state = adapter.snapshot();
        assert!(state.running, "Speakers still play");
        let row = state.speaker(&id).unwrap();
        assert!(
            !row.enabled,
            "the PIN session ended with the stream: on, it would stay silent"
        );
        assert_eq!(state.pin_prompt, None, "no prompt opens by itself");
        assert!(
            !starts_a_pairing(&fake.take_calls()),
            "never paired by itself"
        );
        assert!(
            messages(&adapter).contains(&NoticeMessage::AirPlayCantPlay {
                speaker: "Den".to_owned(),
                problem: ui_model::AirPlayProblem::NeedsPin,
            }),
            "{:?}",
            messages(&adapter)
        );

        adapter.set_speaker_enabled(&id, true);
        assert_eq!(
            fake.take_calls(),
            [Call::StartPairing(id_of(&den))],
            "the next click asks for a new code"
        );
    }

    // covers: S223
    #[test]
    fn an_every_time_speaker_turned_on_by_hand_goes_off_with_a_notice_when_the_pc_sleeps() {
        let (mut adapter, fake, den) = every_time_adapter();
        let id = ap(&den);
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&den, PairingEvent::PinRequested);
        adapter.poll();
        adapter.submit_pin(&id, "4821");
        fake.pairing(&den, PairingEvent::PairedForSession);
        adapter.poll();
        fake.state(&den, AirPlayState::Playing);
        adapter.poll();
        assert!(adapter.snapshot().speaker(&id).unwrap().enabled);

        adapter
            .audio
            .notify_power(crate::audio::controller::PowerNotice::Suspend);
        fake.take_calls();
        adapter.poll();
        adapter.poll();
        let state = adapter.snapshot();
        assert!(
            !state.speaker(&id).unwrap().enabled,
            "sleep ends the stream, and the PIN session with it"
        );
        assert_eq!(state.pin_prompt, None, "no prompt opens by itself");
        assert!(
            !starts_a_pairing(&fake.take_calls()),
            "never paired by itself"
        );
        assert!(
            messages(&adapter).contains(&NoticeMessage::AirPlayCantPlay {
                speaker: "Den".to_owned(),
                problem: ui_model::AirPlayProblem::NeedsPin,
            }),
            "{:?}",
            messages(&adapter)
        );
    }

    // covers: S223
    #[test]
    fn an_every_time_speaker_whose_pin_prompt_outlives_the_stream_turns_on_once_paired() {
        let (mut adapter, fake, den) = every_time_adapter();
        let id = ap(&den);
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&den, PairingEvent::PinRequested);
        adapter.poll();

        adapter.set_running(false);
        adapter.poll();
        assert!(
            adapter.snapshot().pin_prompt.is_some(),
            "the prompt waits for its PIN"
        );
        adapter.submit_pin(&id, "4821");
        fake.pairing(&den, PairingEvent::PairedForSession);
        adapter.poll();
        assert!(
            adapter.snapshot().speaker(&id).unwrap().enabled,
            "the user's pairing turns it on"
        );
    }

    // covers: S223
    #[test]
    fn an_every_time_pairing_that_fails_after_the_stream_ended_says_it_needs_a_pin() {
        for kind in [ErrorKind::PairingFailed, ErrorKind::Unreachable] {
            let (mut adapter, fake, den) = every_time_adapter();
            let id = ap(&den);
            turn_on(&mut adapter, SPEAKERS);
            adapter.set_speaker_enabled(&id, true);
            fake.pairing(&den, PairingEvent::PinRequested);
            adapter.poll();
            adapter.set_running(false);
            adapter.poll();

            adapter.submit_pin(&id, "4821");
            fake.pairing(
                &den,
                PairingEvent::Failed {
                    error: SessionError::new(kind),
                    wrong_pin: false,
                },
            );
            adapter.poll();
            assert!(!adapter.snapshot().speaker(&id).unwrap().enabled);
            assert!(
                messages(&adapter).contains(&NoticeMessage::AirPlayCantPlay {
                    speaker: "Den".to_owned(),
                    problem: ui_model::AirPlayProblem::NeedsPin,
                }),
                "{kind:?}: {:?}",
                messages(&adapter)
            );
            assert!(
                !adapter.airplay_on_by_hand.contains(&id_of(&den)),
                "the click's mark ends with its pairing"
            );
        }
    }

    // covers: S223
    #[test]
    fn closing_the_pin_prompt_after_the_stream_ended_drops_the_by_hand_mark() {
        let (mut adapter, fake, den) = every_time_adapter();
        let id = ap(&den);
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&den, PairingEvent::PinRequested);
        adapter.poll();
        adapter.set_running(false);
        adapter.poll();

        adapter.cancel_pairing(&id);
        adapter.poll();
        assert!(!adapter.snapshot().speaker(&id).unwrap().enabled);
        assert!(
            !adapter.airplay_on_by_hand.contains(&id_of(&den)),
            "closing the prompt cancels the click"
        );
    }

    fn fail_pairing(fake: &FakeAirPlay, tv: &Device, kind: ErrorKind) {
        fake.pairing(
            tv,
            PairingEvent::Failed {
                error: SessionError::new(kind),
                wrong_pin: false,
            },
        );
    }

    fn says_cant_play(adapter: &AudioAdapter<MockBackend>, problem: ui_model::AirPlayProblem) {
        assert!(
            messages(adapter).contains(&NoticeMessage::AirPlayCantPlay {
                speaker: "Den".to_owned(),
                problem,
            }),
            "{:?}",
            messages(adapter)
        );
    }

    /// Types the password, then the PIN the Apple TV asks for next, which
    /// it turns down.
    fn type_password_and_fail_the_pin(
        adapter: &mut AudioAdapter<MockBackend>,
        fake: &FakeAirPlay,
        tv: &Device,
    ) {
        let id = ap(tv);
        adapter.submit_password(&id, "hunter2");
        fake.pairing(tv, PairingEvent::PinRequested);
        adapter.poll();
        adapter.submit_pin(&id, "4821");
        fail_pairing(fake, tv, ErrorKind::PairingFailed);
        adapter.poll();
    }

    // covers: S223
    #[test]
    fn an_every_time_pairing_whose_password_prompt_outlived_the_stream_says_it_needs_a_pin() {
        let (mut adapter, fake, den) = every_time_adapter();
        let id = ap(&den);
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&id, true);
        fail_pairing(&fake, &den, ErrorKind::PasswordRequired);
        adapter.poll();
        adapter.set_running(false);
        adapter.poll();
        adapter
            .audio
            .refuse_captures(Some(BackendError::DeviceGone));

        type_password_and_fail_the_pin(&mut adapter, &fake, &den);
        assert!(!adapter.running(), "no new stream started");
        assert!(!adapter.snapshot().speaker(&id).unwrap().enabled);
        says_cant_play(&adapter, ui_model::AirPlayProblem::NeedsPin);
    }

    // covers: S223
    #[test]
    fn an_every_time_pairing_that_asks_for_a_password_after_the_stream_ended_says_it_needs_a_pin() {
        let (mut adapter, fake, den) = every_time_adapter();
        let id = ap(&den);
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&id, true);
        adapter.set_running(false);
        adapter.poll();
        adapter
            .audio
            .refuse_captures(Some(BackendError::DeviceGone));

        fail_pairing(&fake, &den, ErrorKind::PasswordRequired);
        adapter.poll();
        type_password_and_fail_the_pin(&mut adapter, &fake, &den);
        assert!(!adapter.running(), "no new stream started");
        says_cant_play(&adapter, ui_model::AirPlayProblem::NeedsPin);
    }

    // covers: S223
    #[test]
    fn an_every_time_pairing_whose_password_starts_a_new_stream_says_pairing_failed() {
        let (mut adapter, fake, den) = every_time_adapter();
        let id = ap(&den);
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&id, true);
        fail_pairing(&fake, &den, ErrorKind::PasswordRequired);
        adapter.poll();
        adapter.set_running(false);
        adapter.poll();

        type_password_and_fail_the_pin(&mut adapter, &fake, &den);
        assert!(adapter.running(), "the typed password started a new stream");
        says_cant_play(&adapter, ui_model::AirPlayProblem::PairingFailed);
    }

    // covers: S223
    #[test]
    fn an_every_time_pairing_that_fails_once_a_new_stream_runs_says_pairing_failed() {
        let (mut adapter, fake, den) = every_time_adapter();
        let id = ap(&den);
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&den, PairingEvent::PinRequested);
        adapter.poll();
        adapter.set_running(false);
        adapter.poll();
        adapter.set_running(true);
        adapter.poll();
        assert!(adapter.running(), "the new stream runs");

        adapter.submit_pin(&id, "4821");
        fail_pairing(&fake, &den, ErrorKind::PairingFailed);
        adapter.poll();
        says_cant_play(&adapter, ui_model::AirPlayProblem::PairingFailed);
    }

    // covers: S223
    #[test]
    fn an_every_time_pairing_under_way_at_a_sleep_that_fails_after_the_wake_says_pairing_failed() {
        let (mut adapter, fake, den) = every_time_adapter();
        let id = ap(&den);
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&den, PairingEvent::PinRequested);
        adapter.poll();

        adapter
            .audio
            .notify_power(crate::audio::controller::PowerNotice::Suspend);
        adapter.poll();
        adapter
            .audio
            .notify_power(crate::audio::controller::PowerNotice::Resume);
        adapter.poll();
        assert!(adapter.running(), "the woken stream runs");

        adapter.submit_pin(&id, "4821");
        fail_pairing(&fake, &den, ErrorKind::PairingFailed);
        adapter.poll();
        says_cant_play(&adapter, ui_model::AirPlayProblem::PairingFailed);
    }

    // covers: S223
    #[test]
    fn an_every_time_speaker_whose_password_prompt_waits_in_line_turns_on_once_paired() {
        let (mut adapter, fake, den) = every_time_adapter();
        let study = airplay2_every_time_tv(11, "Study");
        fake.appear(&study);
        adapter.poll();
        turn_on(&mut adapter, SPEAKERS);
        for tv in [&study, &den] {
            adapter.set_speaker_enabled(&ap(tv), true);
            fake.pairing(
                tv,
                PairingEvent::Failed {
                    error: SessionError::new(ErrorKind::PasswordRequired),
                    wrong_pin: false,
                },
            );
            adapter.poll();
        }
        assert_eq!(adapter.snapshot().password_prompt.unwrap().name, "Study");

        adapter.set_running(false);
        adapter.poll();
        let id = ap(&den);
        adapter.submit_password(&id, "hunter2");
        fake.pairing(&den, PairingEvent::PinRequested);
        adapter.poll();
        adapter.submit_pin(&id, "4821");
        fake.pairing(&den, PairingEvent::PairedForSession);
        adapter.poll();
        assert!(
            adapter.snapshot().speaker(&id).unwrap().enabled,
            "the prompt waiting behind another one still counts"
        );
    }

    // covers: S223, P182
    #[test]
    fn an_every_time_speaker_turned_on_by_hand_goes_off_with_a_notice_when_the_sender_fails() {
        let (mut adapter, fake, den) = every_time_adapter();
        let id = ap(&den);
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&den, PairingEvent::PinRequested);
        adapter.poll();
        adapter.submit_pin(&id, "4821");
        fake.pairing(&den, PairingEvent::PairedForSession);
        adapter.poll();
        fake.state(&den, AirPlayState::Playing);
        adapter.poll();

        fake.stop_running();
        adapter.poll();
        let state = adapter.snapshot();
        assert!(
            !state.speaker(&id).is_some_and(|row| row.enabled),
            "Retry starts a new stream, which needs a new PIN"
        );
        assert!(
            messages(&adapter).contains(&NoticeMessage::AirPlayCantPlay {
                speaker: "Den".to_owned(),
                problem: ui_model::AirPlayProblem::NeedsPin,
            }),
            "{:?}",
            messages(&adapter)
        );

        let next = FakeAirPlay::new();
        next.set_airplay2(true);
        let started = next.clone();
        adapter.audio.set_airplay_starter(Box::new(move || {
            Some(StartedSender::browsing(started.link(), None))
        }));
        adapter.retry_airplay();
        next.appear(&den);
        adapter.poll();
        assert!(!adapter.snapshot().speaker(&id).unwrap().enabled);
        next.take_calls();
        adapter.set_speaker_enabled(&id, true);
        assert_eq!(
            next.take_calls(),
            [Call::StartPairing(id_of(&den))],
            "after Retry the next click asks for a new code"
        );
    }

    // covers: S223, P182
    #[test]
    fn an_every_time_speaker_whose_pin_prompt_is_open_keeps_it_when_it_appears_again() {
        let (mut adapter, fake, den) = every_time_adapter();
        let id = ap(&den);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&den, PairingEvent::PinRequested);
        adapter.poll();
        fake.take_calls();

        fake.gone(&den);
        adapter.poll();
        fake.appear(&den);
        adapter.poll();
        assert_eq!(
            adapter
                .snapshot()
                .pin_prompt
                .map(|prompt| prompt.speaker_id),
            Some(id.clone())
        );
        assert!(
            !fake
                .take_calls()
                .iter()
                .any(|call| matches!(call, Call::CancelPairing(_))),
            "the pairing goes on"
        );
        assert!(messages(&adapter).is_empty());
        adapter.submit_pin(&id, "4821");
        fake.pairing(&den, PairingEvent::PairedForSession);
        adapter.poll();
        let state = adapter.snapshot();
        assert!(state.speaker(&id).unwrap().enabled);
        assert!(state.running);
    }

    // covers: S223, P182
    #[test]
    fn a_listed_speaker_turned_on_by_hand_keeps_its_session_when_it_starts_asking_every_time() {
        use crate::audio::pairings::tests::homekit;

        let (mut adapter, fake, loft) = airplay2_adapter(true);
        let id = ap(&loft);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&loft, PairingEvent::PinRequested);
        adapter.poll();
        adapter.submit_pin(&id, "4821");
        fake.pairing(&loft, PairingEvent::HomeKitPaired(homekit(0x33)));
        adapter.poll();
        assert!(adapter.snapshot().speaker(&id).unwrap().enabled);
        fake.take_calls();

        // Its TV is set to ask for a code every time while it is listed.
        fake.appear(&airplay2_every_time_tv(9, "Loft"));
        adapter.poll();
        let state = adapter.snapshot();
        let row = state.speaker(&id).unwrap();
        assert!(
            row.paired && !row.code_every_time,
            "its stored credentials outweigh the flag"
        );
        assert!(
            !fake
                .take_calls()
                .iter()
                .any(|call| matches!(call, Call::Remove(_))),
            "a session under way isn't ended for it"
        );
    }

    /// The sender over `audio` with the AirPlay 2 switch on, the HomeKit
    /// credentials an earlier run kept for `tv`, and `tv` listed.
    fn with_stored_credentials(audio: &mut MockBackend, tv: &Device) -> FakeAirPlay {
        use crate::audio::pairings::tests::homekit;

        let fake = FakeAirPlay::new();
        fake.set_airplay2(true);
        let mut store = PairingStore::in_memory();
        store.open_airplay2();
        store
            .insert_homekit(&id_of(tv), homekit(0x33))
            .expect("kept in memory");
        audio.set_airplay_with_pairings(fake.link(), None, store);
        fake.appear(tv);
        fake
    }

    /// Den, which asks for a code every time, listed with the HomeKit
    /// credentials of an earlier run and marked for auto-connect.
    fn stored_every_time_adapter() -> (AudioAdapter<MockBackend>, FakeAirPlay, Device) {
        let den = airplay2_every_time_tv(10, "Den");
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        let fake = with_stored_credentials(&mut audio, &den);
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        adapter.poll();
        adapter.set_auto_connect(&ap(&den), true);
        fake.take_calls();
        (adapter, fake, den)
    }

    /// [`stored_every_time_adapter`] after Den dropped out of view and came
    /// back, so auto-connect switched it on.
    fn auto_connected_with_stored_credentials() -> (AudioAdapter<MockBackend>, FakeAirPlay, Device)
    {
        let (mut adapter, fake, den) = stored_every_time_adapter();
        fake.gone(&den);
        adapter.poll();
        fake.appear(&den);
        adapter.poll();
        (adapter, fake, den)
    }

    fn starts_a_pairing(calls: &[Call]) -> bool {
        calls
            .iter()
            .any(|call| matches!(call, Call::StartPairing(_)))
    }

    // covers: S223, P182
    #[test]
    fn a_speaker_asking_every_time_with_stored_credentials_auto_connects_and_joins_with_them() {
        let (adapter, fake, den) = auto_connected_with_stored_credentials();
        let id = ap(&den);
        let state = adapter.snapshot();
        let row = state.speaker(&id).unwrap();
        assert!(row.paired && !row.code_every_time, "{row:?}");
        assert_eq!(row.availability, Availability::Open);
        assert!(row.enabled, "auto-connect turned it on");
        assert!(state.running);
        let calls = fake.take_calls();
        assert!(calls.contains(&Call::HomeKit(id_of(&den))), "{calls:?}");
        assert!(!starts_a_pairing(&calls), "{calls:?}");
        assert_eq!(state.pin_prompt, None);
        assert!(messages(&adapter).is_empty());
    }

    // covers: S222, S223, P182
    #[test]
    fn a_speaker_asking_every_time_saved_on_with_stored_credentials_stays_on_at_a_launch() {
        let dir = test_dir("adapter-saved-on-every-time-stored");
        let path = dir.join(settings::FILE_NAME);
        let launch_with = |tv: &Device| {
            let mut audio = launch_audio();
            let fake = with_stored_credentials(&mut audio, tv);
            (audio, fake)
        };
        let (audio, _fake) = launch_with(&airplay2_tv(10, "Den"));
        let mut adapter = launch(audio, &path);
        adapter.poll();
        let id = ap(&airplay2_tv(10, "Den"));
        adapter.set_speaker_enabled(&id, true);
        adapter.set_auto_connect(&id, true);
        assert!(adapter.snapshot().speaker(&id).unwrap().enabled);
        adapter.save_settings();
        drop(adapter);

        // The TV asks for a code every time now; the credentials stay.
        let den = airplay2_every_time_tv(10, "Den");
        let (audio, fake) = launch_with(&den);
        let mut adapter = launch(audio, &path);
        adapter.poll();
        adapter.poll();
        let state = adapter.snapshot();
        let row = state.speaker(&id).unwrap();
        assert!(row.enabled, "a switch restored as on stays on");
        assert!(row.paired && !row.code_every_time, "{row:?}");
        assert!(state.running);
        let calls = fake.take_calls();
        assert!(calls.contains(&Call::HomeKit(id_of(&den))), "{calls:?}");
        assert!(!starts_a_pairing(&calls), "{calls:?}");
        assert!(messages(&adapter).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S223, P182
    #[test]
    fn a_rejected_verify_turns_an_auto_connected_every_time_speaker_off_with_a_pin_notice() {
        let (mut adapter, fake, den) = auto_connected_with_stored_credentials();
        let id = ap(&den);
        fake.take_calls();
        fake.fail(&den, ErrorKind::PairingRequired);
        adapter.poll();
        let state = adapter.snapshot();
        let row = state.speaker(&id).unwrap();
        assert!(!row.enabled);
        assert!(row.code_every_time && !row.paired, "{row:?}");
        assert_eq!(state.pin_prompt, None, "no prompt opens by itself");
        assert!(
            !starts_a_pairing(&fake.take_calls()),
            "never paired by itself"
        );
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::AirPlayCantPlay {
                speaker: "Den".to_owned(),
                problem: ui_model::AirPlayProblem::NeedsPin,
            }]
        );
    }

    // covers: S223, P182
    #[test]
    fn after_a_rejected_verify_an_every_time_speaker_stays_off_without_a_second_verify() {
        let (mut adapter, fake, den) = auto_connected_with_stored_credentials();
        let id = ap(&den);
        fake.fail(&den, ErrorKind::PairingRequired);
        adapter.poll();
        fake.take_calls();

        for _ in 0..2 {
            fake.gone(&den);
            adapter.poll();
            fake.appear(&den);
            adapter.poll();
            let row = speaker_of(&adapter, &id);
            assert!(!row.enabled && row.code_every_time, "{row:?}");
            let calls = fake.take_calls();
            assert!(
                !calls
                    .iter()
                    .any(|call| matches!(call, Call::Add { .. } | Call::StartPairing(_))),
                "{calls:?}"
            );
        }
    }

    // covers: S223, P182
    #[test]
    fn a_verify_that_ends_without_a_rejection_marks_nothing_and_names_no_pin() {
        for kind in [
            ErrorKind::Busy,
            ErrorKind::Refused,
            ErrorKind::Lost,
            ErrorKind::PairingFailed,
        ] {
            let (mut adapter, fake, den) = auto_connected_with_stored_credentials();
            let id = ap(&den);
            fake.take_calls();
            if kind == ErrorKind::PairingFailed {
                // The notice comes with the second failed retry (S222).
                for _ in 0..3 {
                    fake.refuse_for_state(&den);
                }
            } else {
                fake.fail(&den, kind);
            }
            adapter.poll();
            let state = adapter.snapshot();
            let row = state.speaker(&id).unwrap();
            assert!(row.paired && !row.code_every_time, "{kind:?}: {row:?}");
            assert_eq!(state.pin_prompt, None, "{kind:?}");
            assert!(!starts_a_pairing(&fake.take_calls()), "{kind:?}");
            assert!(
                !messages(&adapter).iter().any(|message| matches!(
                    message,
                    NoticeMessage::AirPlayCantPlay {
                        problem: ui_model::AirPlayProblem::NeedsPin,
                        ..
                    }
                )),
                "{kind:?}: {:?}",
                messages(&adapter)
            );
            if kind == ErrorKind::PairingFailed {
                assert!(
                    messages(&adapter).iter().any(|message| matches!(
                        message,
                        NoticeMessage::AirPlayRetrying {
                            problem: ui_model::AirPlayProblem::Refused,
                            ..
                        }
                    )),
                    "{:?}",
                    messages(&adapter)
                );
            }
        }
    }

    // covers: S223, P182
    #[test]
    fn credentials_turned_down_earlier_this_run_keep_an_every_time_speaker_from_auto_connecting() {
        let den = airplay2_tv(10, "Den");
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        let fake = with_stored_credentials(&mut audio, &den);
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        adapter.poll();
        let id = ap(&den);
        // Turned on by hand, it turns the stored credentials down and the
        // user closes the PIN prompt.
        adapter.set_speaker_enabled(&id, true);
        fake.fail(&den, ErrorKind::PairingRequired);
        adapter.poll();
        fake.pairing(&den, PairingEvent::PinRequested);
        adapter.poll();
        adapter.cancel_pairing(&id);
        fake.pairing(&den, PairingEvent::Stopped);
        adapter.poll();
        adapter.set_auto_connect(&id, true);
        fake.take_calls();

        // The TV is set to ask for a code every time, drops out of view
        // and comes back.
        let every_time = airplay2_every_time_tv(10, "Den");
        fake.change(&every_time);
        adapter.poll();
        fake.gone(&every_time);
        adapter.poll();
        fake.appear(&every_time);
        adapter.poll();
        let row = speaker_of(&adapter, &id);
        assert!(
            !row.enabled && row.code_every_time && !row.paired,
            "{row:?}"
        );
        let calls = fake.take_calls();
        assert!(
            !calls
                .iter()
                .any(|call| matches!(call, Call::Add { .. } | Call::StartPairing(_))),
            "{calls:?}"
        );
    }

    // covers: S223, P182
    #[test]
    fn an_every_time_speaker_with_stored_credentials_turned_on_by_hand_verifies_before_the_pin() {
        let (mut adapter, fake, den) = stored_every_time_adapter();
        let id = ap(&den);
        adapter.set_speaker_enabled(&id, true);
        let calls = fake.take_calls();
        assert!(calls.contains(&Call::HomeKit(id_of(&den))), "{calls:?}");
        assert!(!starts_a_pairing(&calls), "no PIN before the verify");

        fake.fail(&den, ErrorKind::PairingRequired);
        adapter.poll();
        assert!(
            fake.take_calls().contains(&Call::StartPairing(id_of(&den))),
            "the rejection asks for the PIN"
        );
        fake.pairing(&den, PairingEvent::PinRequested);
        adapter.poll();
        assert_eq!(
            adapter
                .snapshot()
                .pin_prompt
                .map(|prompt| prompt.speaker_id),
            Some(id)
        );
        assert!(messages(&adapter).is_empty(), "the prompt says it all");
    }

    /// [`airplay2_adapter`] with Study, which plays over AirPlay 2 with no
    /// code, switched on by auto-connect as it appeared, not by hand.
    fn auto_connected_study() -> (AudioAdapter<MockBackend>, FakeAirPlay, Device) {
        let (mut adapter, fake, _) = airplay2_adapter(true);
        let study = airplay2_device(11, "Study", false);
        fake.appear(&study);
        adapter.poll();
        adapter.set_auto_connect(&ap(&study), true);
        fake.gone(&study);
        adapter.poll();
        fake.appear(&study);
        adapter.poll();
        assert!(adapter.snapshot().speaker(&ap(&study)).unwrap().enabled);
        fake.take_calls();
        (adapter, fake, study)
    }

    // covers: S223, P182
    #[test]
    fn a_listed_speaker_on_by_itself_goes_off_once_it_asks_every_time() {
        let (mut adapter, fake, study) = auto_connected_study();
        let id = ap(&study);

        fake.change(&airplay2_every_time_tv(11, "Study"));
        adapter.poll();
        let state = adapter.snapshot();
        let row = state.speaker(&id).unwrap();
        assert!(row.code_every_time);
        assert!(!row.enabled, "it waits for the user");
        assert!(
            !fake
                .take_calls()
                .iter()
                .any(|call| matches!(call, Call::StartPairing(_))),
            "no code is asked for by itself"
        );
    }

    // covers: S223, P182
    #[test]
    fn a_listed_speaker_on_by_itself_that_plays_keeps_its_session_when_it_asks_every_time() {
        let (mut adapter, fake, study) = auto_connected_study();
        let id = ap(&study);
        fake.state(&study, AirPlayState::Playing);
        adapter.poll();
        fake.take_calls();

        fake.change(&airplay2_every_time_tv(11, "Study"));
        adapter.poll();
        assert!(adapter.snapshot().speaker(&id).unwrap().enabled);
        assert!(
            !fake
                .take_calls()
                .iter()
                .any(|call| matches!(call, Call::Remove(_))),
            "a session that plays isn't ended for it"
        );
    }

    /// [`airplay2_adapter`] with Loft's PIN prompt open, after Loft dropped
    /// out of view and came back listed as able to play, so auto-connect
    /// switched it on while its pairing runs.
    fn auto_connected_while_pairing() -> (AudioAdapter<MockBackend>, FakeAirPlay, Device) {
        let (mut adapter, fake, loft) = airplay2_adapter(true);
        let id = ap(&loft);
        adapter.set_auto_connect(&id, true);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&loft, PairingEvent::PinRequested);
        adapter.poll();
        fake.take_calls();
        fake.gone(&loft);
        adapter.poll();
        fake.appear(&airplay2_device(9, "Loft", false));
        adapter.poll();
        (adapter, fake, loft)
    }

    // covers: S223
    #[test]
    fn no_session_starts_for_a_speaker_whose_pin_pairing_runs() {
        let (adapter, fake, loft) = auto_connected_while_pairing();
        let id = ap(&loft);
        assert!(
            !fake
                .take_calls()
                .iter()
                .any(|call| matches!(call, Call::Add { .. } | Call::StartPairing(_))),
            "a session would pair anew, and the TV would show a new code"
        );
        assert_eq!(
            adapter
                .snapshot()
                .pin_prompt
                .map(|prompt| prompt.speaker_id),
            Some(id)
        );
    }

    // covers: S223
    #[test]
    fn a_speaker_switched_on_while_its_pairing_runs_ends_off_when_the_pairing_ends_unpaired() {
        for cancelled in [true, false] {
            let (mut adapter, fake, loft) = auto_connected_while_pairing();
            let id = ap(&loft);
            if cancelled {
                adapter.cancel_pairing(&id);
            } else {
                fake.pairing(
                    &loft,
                    PairingEvent::Failed {
                        error: SessionError::new(ErrorKind::PairingFailed),
                        wrong_pin: false,
                    },
                );
                adapter.poll();
            }
            adapter.poll();
            let state = adapter.snapshot();
            assert!(
                !state.speaker(&id).unwrap().enabled,
                "cancelled: {cancelled}"
            );
            assert!(
                !fake
                    .take_calls()
                    .iter()
                    .any(|call| matches!(call, Call::Add { .. })),
                "cancelled: {cancelled}"
            );
        }
    }

    // covers: S223, S383
    #[test]
    fn a_speaker_that_asks_for_a_code_once_still_auto_connects() {
        use crate::audio::pairings::tests::homekit;

        let (mut adapter, fake, loft) = airplay2_adapter(true);
        let id = ap(&loft);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&loft, PairingEvent::PinRequested);
        adapter.poll();
        adapter.submit_pin(&id, "4821");
        fake.pairing(&loft, PairingEvent::HomeKitPaired(homekit(0x33)));
        adapter.poll();
        adapter.set_auto_connect(&id, true);
        adapter.set_speaker_enabled(&id, false);
        fake.gone(&loft);
        adapter.poll();
        fake.appear(&loft);
        adapter.poll();
        let state = adapter.snapshot();
        assert!(state.speaker(&id).unwrap().enabled);
        assert!(state.running);
    }

    // covers: S222 (a receiver that can't play isn't listed, as on the Mac)
    #[test]
    fn a_receiver_that_cannot_play_is_not_listed() {
        let (mut adapter, fake, loft) = airplay2_adapter(false);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let tv = device(
            3,
            "TV",
            &["txtvers=1", "cn=0,1", "et=0", "tp=UDP", "sf=0x8"],
        );
        let old = device(4, "Old", &["txtvers=1", "cn=0,1", "et=1", "tp=UDP"]);
        for receiver in [&kitchen, &tv, &old] {
            fake.appear(receiver);
        }
        adapter.poll();
        let state = adapter.snapshot();
        let listed: Vec<&str> = [&kitchen, &tv, &old, &loft]
            .into_iter()
            .filter(|receiver| state.speaker(&ap(receiver)).is_some())
            .map(|receiver| receiver.name.as_str())
            .collect();
        assert_eq!(listed, ["Kitchen"]);
    }

    // covers: S222 (a pair that can't play stays listed with its first member's reason)
    #[test]
    fn a_stereo_pair_that_cannot_play_stays_listed() {
        use crate::audio::airplay::tests::stereo_pair;

        let (mut adapter, fake, _) = airplay2_adapter(true);
        // Both members ask for a PIN, which a pair can't take yet.
        let (pair, _, _) = stereo_pair();
        for member in [
            airplay2_device(21, "Left", true),
            airplay2_device(22, "Right", true),
        ] {
            fake.appear_in(&member, &pair);
        }
        fake.target(&pair);
        adapter.poll();
        let state = adapter.snapshot();
        let row = state.speaker("ap:pair:5f0c").expect("the pair's row");
        assert_eq!(row.availability, Availability::PairingNotYet);
    }

    // covers: S312
    #[test]
    fn an_airplay2_speaker_row_says_airplay_2_only_with_the_switch_on() {
        let (adapter, _, loft) = airplay2_adapter(false);
        assert!(
            adapter.snapshot().speaker(&ap(&loft)).is_none(),
            "with the switch off it can't play, so it isn't listed"
        );

        let (mut adapter, fake, loft) = airplay2_adapter(true);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        fake.appear(&kitchen);
        adapter.poll();
        let state = adapter.snapshot();
        assert_eq!(
            state.speaker(&ap(&loft)).unwrap().kind,
            SpeakerKind::AirPlay2
        );
        // A receiver AirPlay 1 drives stays "AirPlay" with the switch on.
        assert_eq!(
            state.speaker(&ap(&kitchen)).unwrap().kind,
            SpeakerKind::AirPlay
        );
    }

    /// Under the AirPlay 2 flag (spec S312) the sender's path is on with the
    /// switch off: an AirPlay 2 only receiver plays over AirPlay 2, and one
    /// that speaks both follows the sender's preference, which the flag sets.
    // covers: S312
    #[test]
    fn under_the_airplay2_flag_the_preference_moves_a_dual_receiver_to_airplay2() {
        for (preferred, dual_kind) in [(false, SpeakerKind::AirPlay), (true, SpeakerKind::AirPlay2)]
        {
            let mut audio = MockBackend::empty();
            audio.connect_output(SPEAKERS, "Speakers");
            let fake = FakeAirPlay::new();
            fake.set_airplay2(true);
            fake.set_airplay2_preferred(preferred);
            audio.set_airplay(fake.link(), None);
            let homepod = airplay2_device(9, "HomePod", false);
            let den = dual_device(12, "Den");
            fake.appear(&homepod);
            fake.appear(&den);
            let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
            adapter.airplay2_auto = true;
            adapter.poll();
            let state = adapter.snapshot();
            let row = state.speaker(&ap(&homepod)).unwrap();
            assert_eq!(row.kind, SpeakerKind::AirPlay2, "preferred {preferred}");
            assert_eq!(row.availability, Availability::Open);
            let row = state.speaker(&ap(&den)).unwrap();
            assert_eq!(row.kind, dual_kind, "preferred {preferred}");
            assert_eq!(row.availability, Availability::Open);
        }
    }

    /// A receiver that speaks both, which the preference sends to AirPlay 2,
    /// plays over AirPlay 1 while the AirPlay 2 place is taken (P214): its
    /// row names the path its session takes (spec S313).
    // covers: S313
    #[test]
    fn a_dual_receiver_reads_the_path_its_session_takes() {
        use audiosync_airplay::discovery::ProtocolPath;
        use audiosync_airplay::sender::{SpeakerEvent, SpeakerState};

        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        let fake = FakeAirPlay::new();
        fake.set_airplay2(true);
        fake.set_airplay2_preferred(true);
        audio.set_airplay(fake.link(), None);
        let den = dual_device(12, "Den");
        fake.appear(&den);
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        adapter.airplay2_auto = true;
        adapter.poll();
        let kind = |adapter: &AudioAdapter<MockBackend>| {
            adapter.snapshot().speaker(&ap(&den)).unwrap().kind
        };
        assert_eq!(kind(&adapter), SpeakerKind::AirPlay2);
        adapter.set_speaker_enabled(&ap(&den), true);
        let speaker_event = |event: SpeakerEvent| {
            fake.push(SenderEvent::Speaker {
                key: den.key.clone(),
                event,
            });
        };

        speaker_event(SpeakerEvent::Path(ProtocolPath::AirPlay1));
        speaker_event(SpeakerEvent::State(SpeakerState::Connecting));
        adapter.poll();
        assert_eq!(
            kind(&adapter),
            SpeakerKind::AirPlay,
            "it plays over AirPlay 1"
        );
        speaker_event(SpeakerEvent::State(SpeakerState::Stopped));
        adapter.poll();
        assert_eq!(
            kind(&adapter),
            SpeakerKind::AirPlay2,
            "stopped: the path a new session takes"
        );
        speaker_event(SpeakerEvent::Path(ProtocolPath::AirPlay1));
        speaker_event(SpeakerEvent::Path(ProtocolPath::AirPlay2));
        adapter.poll();
        assert_eq!(
            kind(&adapter),
            SpeakerKind::AirPlay2,
            "a later session got the place"
        );
    }

    /// After `speaker` turned its stored key down: the row asks for a code
    /// again, it is off with a notice saying it needs a PIN, and switching it
    /// on starts a new pairing, which replaces the kept key.
    fn assert_asks_for_its_pin_again(
        adapter: &mut AudioAdapter<MockBackend>,
        fake: &FakeAirPlay,
        speaker: &Device,
        name: &str,
    ) {
        let id = ap(speaker);
        let state = adapter.snapshot();
        assert_eq!(state.pin_prompt, None, "no prompt opens by itself");
        let row = state.speaker(&id).unwrap();
        assert!(!row.enabled && !row.paired);
        assert_eq!(row.availability, Availability::NeedsCode);
        assert!(!state.running);
        assert_eq!(
            messages(adapter),
            [NoticeMessage::AirPlayCantPlay {
                speaker: name.to_owned(),
                problem: ui_model::AirPlayProblem::NeedsPin,
            }]
        );
        fake.take_calls();
        adapter.set_speaker_enabled(&id, true);
        assert_eq!(fake.take_calls(), [Call::StartPairing(id_of(speaker))]);
        assert!(messages(adapter).is_empty(), "a new attempt clears it");
    }

    // covers: S223
    #[test]
    fn an_apple_tv_that_turns_its_stored_key_down_asks_for_a_pin_again() {
        let (mut adapter, fake, tv) = apple_tv_adapter();
        let id = ap(&tv);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&tv, PairingEvent::PinRequested);
        adapter.poll();
        adapter.submit_pin(&id, "4821");
        fake.pairing(
            &tv,
            PairingEvent::Paired(credentials("0123456789ABCDEF", 0x11)),
        );
        adapter.poll();
        assert!(adapter.snapshot().speaker(&id).unwrap().paired);
        fake.state(&tv, AirPlayState::Playing);

        fake.fail(&tv, ErrorKind::PairingRequired);
        adapter.poll();
        assert_asks_for_its_pin_again(&mut adapter, &fake, &tv, "Den TV");
    }

    // covers: S223
    #[test]
    fn an_airplay2_speaker_that_turns_its_stored_key_down_asks_for_a_pin_again() {
        use crate::audio::pairings::tests::homekit;

        let (mut adapter, fake, loft) = airplay2_adapter(true);
        let id = ap(&loft);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&loft, PairingEvent::PinRequested);
        adapter.poll();
        adapter.submit_pin(&id, "4821");
        fake.pairing(&loft, PairingEvent::HomeKitPaired(homekit(0x33)));
        adapter.poll();
        assert!(adapter.snapshot().speaker(&id).unwrap().paired);
        fake.state(&loft, AirPlayState::Playing);

        fake.fail(&loft, ErrorKind::PairingRequired);
        adapter.poll();
        assert_asks_for_its_pin_again(&mut adapter, &fake, &loft, "Loft");
    }

    // covers: S223
    #[test]
    fn a_failed_pairing_closes_the_prompt_with_a_notice() {
        let (mut adapter, fake, tv) = apple_tv_adapter();
        let id = ap(&tv);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&tv, PairingEvent::PinRequested);
        adapter.poll();
        fake.pairing(
            &tv,
            PairingEvent::Failed {
                error: SessionError::new(ErrorKind::Unreachable),
                wrong_pin: false,
            },
        );
        adapter.poll();
        let state = adapter.snapshot();
        assert_eq!(state.pin_prompt, None);
        assert!(!state.speaker(&id).unwrap().enabled);
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::AirPlayCantPlay {
                speaker: "Den TV".to_owned(),
                problem: ui_model::AirPlayProblem::NotResponding,
            }]
        );
    }

    // The TV closed the connection under the open prompt; the window may
    // still take the Enter the user pressed before it closed.
    // covers: S223
    #[test]
    fn enter_in_a_pin_prompt_the_tv_withdrew_does_nothing() {
        let (mut adapter, fake, tv) = apple_tv_adapter();
        let id = ap(&tv);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&tv, PairingEvent::PinRequested);
        adapter.poll();
        fake.pairing(
            &tv,
            PairingEvent::Failed {
                error: SessionError::new(ErrorKind::PairingCancelled),
                wrong_pin: false,
            },
        );
        adapter.poll();
        assert_eq!(adapter.snapshot().pin_prompt, None);
        let notices = messages(&adapter);
        fake.take_calls();

        adapter.submit_pin(&id, "4821");
        adapter.poll();
        assert!(fake.take_calls().is_empty(), "no pairing request is sent");
        let state = adapter.snapshot();
        assert_eq!(state.pin_prompt, None, "no second prompt");
        assert!(!state.speaker(&id).unwrap().enabled);
        assert_eq!(messages(&adapter), notices, "no new notice");
    }

    // covers: S223
    #[test]
    fn a_quick_off_and_on_during_the_pin_wait_shows_one_new_prompt_that_takes_the_new_pin() {
        let (mut adapter, fake, tv) = apple_tv_adapter();
        let id = ap(&tv);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&tv, PairingEvent::PinRequested);
        adapter.poll();
        assert!(adapter.snapshot().pin_prompt.is_some());
        fake.take_calls();

        adapter.set_speaker_enabled(&id, false);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&tv, PairingEvent::Stopped);
        adapter.poll();
        assert_eq!(adapter.snapshot().pin_prompt, None, "the new PIN isn't up");
        fake.pairing(&tv, PairingEvent::PinRequested);
        adapter.poll();
        let starts = fake
            .take_calls()
            .into_iter()
            .filter(|call| matches!(call, Call::StartPairing(_)))
            .count();
        assert_eq!(starts, 1, "one new pairing");
        assert_eq!(
            adapter.snapshot().pin_prompt,
            Some(PinPrompt {
                speaker_id: id.clone(),
                name: "Den TV".to_owned(),
                phase: PinPhase::Ready,
                wrong_pin: false,
            })
        );

        adapter.submit_pin(&id, "9137");
        assert_eq!(
            fake.take_calls(),
            [Call::SubmitPin(id_of(&tv), "9137".to_owned())]
        );
        fake.pairing(
            &tv,
            PairingEvent::Paired(credentials("0123456789ABCDEF", 0x11)),
        );
        adapter.poll();
        let state = adapter.snapshot();
        assert_eq!(state.pin_prompt, None);
        let row = state.speaker(&id).unwrap();
        assert!(row.enabled && row.paired);
        assert!(messages(&adapter).is_empty());
    }

    /// The notices after a pairing on Den TV fails as unsupported for `reason`.
    fn unsupported_pairing_notices(
        reason: audiosync_airplay::error::UnsupportedReason,
    ) -> Vec<NoticeMessage> {
        let (mut adapter, fake, tv) = apple_tv_adapter();
        let id = ap(&tv);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&tv, PairingEvent::PinRequested);
        adapter.poll();
        fake.pairing(
            &tv,
            PairingEvent::Failed {
                error: SessionError::new(ErrorKind::Unsupported(reason)),
                wrong_pin: false,
            },
        );
        adapter.poll();
        let state = adapter.snapshot();
        assert_eq!(state.pin_prompt, None);
        assert!(!state.speaker(&id).unwrap().enabled);
        messages(&adapter)
    }

    // covers: S223
    #[test]
    fn a_pairing_that_needs_airplay2_says_so() {
        use audiosync_airplay::error::UnsupportedReason;
        assert_eq!(
            unsupported_pairing_notices(UnsupportedReason::AirPlay2Only),
            [NoticeMessage::AirPlayCantPlay {
                speaker: "Den TV".to_owned(),
                problem: ui_model::AirPlayProblem::AirPlay2NotYet,
            }]
        );
    }

    // covers: S223
    #[test]
    fn a_pairing_failed_as_unsupported_for_another_reason_keeps_that_reason() {
        use audiosync_airplay::error::UnsupportedReason;
        assert_eq!(
            unsupported_pairing_notices(UnsupportedReason::Methods),
            [NoticeMessage::AirPlayCantPlay {
                speaker: "Den TV".to_owned(),
                problem: ui_model::AirPlayProblem::Unsupported,
            }]
        );
    }

    // covers: S349
    #[test]
    fn auto_connect_never_starts_a_pairing() {
        let (mut adapter, fake, tv) = apple_tv_adapter();
        let id = ap(&tv);
        adapter.set_auto_connect(&id, true);
        fake.gone(&tv);
        adapter.poll();
        fake.appear(&tv);
        adapter.poll();
        assert!(
            !fake
                .take_calls()
                .iter()
                .any(|call| matches!(call, Call::StartPairing(_))),
            "no PIN appears on the TV by itself"
        );
        let state = adapter.snapshot();
        assert_eq!(state.pin_prompt, None);
        assert!(!state.speaker(&id).unwrap().enabled);
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::AirPlayCantPlay {
                speaker: "Den TV".to_owned(),
                problem: ui_model::AirPlayProblem::NeedsPin,
            }]
        );
    }

    // covers: S349
    #[test]
    fn an_open_speaker_that_refused_auto_connect_stays_off_when_it_comes_back() {
        // The last one turns its stored credentials down.
        for (speaker, airplay2, stored) in [
            (airplay2_device(9, "Loft", false), true, false),
            (device(1, "Kitchen", OPEN_TXT), false, false),
            (airplay2_device(10, "Den", false), true, true),
        ] {
            let mut audio = MockBackend::empty();
            audio.connect_output(SPEAKERS, "Speakers");
            let fake = if stored {
                with_stored_credentials(&mut audio, &speaker)
            } else {
                let fake = FakeAirPlay::new();
                fake.set_airplay2(airplay2);
                audio.set_airplay(fake.link(), None);
                fake.appear(&speaker);
                fake
            };
            let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
            adapter.poll();
            let id = ap(&speaker);
            adapter.set_auto_connect(&id, true);
            fake.gone(&speaker);
            adapter.poll();
            fake.appear(&speaker);
            adapter.poll();
            assert!(
                speaker_of(&adapter, &id).enabled,
                "auto-connect turns it on"
            );
            fake.fail(&speaker, ErrorKind::PairingRequired);
            adapter.poll();
            assert!(!speaker_of(&adapter, &id).enabled);
            assert_eq!(messages(&adapter).len(), 1, "{:?}", messages(&adapter));
            adapter.dismiss_all_notices();
            fake.take_calls();

            fake.gone(&speaker);
            adapter.poll();
            fake.appear(&speaker);
            adapter.poll();
            assert!(!speaker_of(&adapter, &id).enabled, "{id}");
            assert!(
                !fake
                    .take_calls()
                    .iter()
                    .any(|call| matches!(call, Call::Add { .. })),
                "{id}"
            );
            assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));

            // The user's switch-on tries it again.
            adapter.set_speaker_enabled(&id, true);
            if stored {
                assert!(starts_a_pairing(&fake.take_calls()), "{id}");
            } else {
                assert!(speaker_of(&adapter, &id).enabled, "{id}");
            }
        }
    }

    // covers: S223, S349
    #[test]
    fn a_speaker_refused_again_right_after_pairing_stays_off_for_auto_connect() {
        use crate::audio::pairings::tests::homekit;

        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        let fake = FakeAirPlay::new();
        fake.set_airplay2(true);
        audio.set_airplay(fake.link(), None);
        let loft = airplay2_device(9, "Loft", false);
        fake.appear(&loft);
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        adapter.poll();
        let id = ap(&loft);
        adapter.set_auto_connect(&id, true);
        adapter.set_speaker_enabled(&id, true);
        fake.fail(&loft, ErrorKind::PairingRequired);
        adapter.poll();
        fake.pairing(&loft, PairingEvent::PinRequested);
        adapter.poll();
        adapter.submit_pin(&id, "4821");
        fake.pairing(&loft, PairingEvent::HomeKitPaired(homekit(0x44)));
        adapter.poll();
        fake.fail(&loft, ErrorKind::PairingRequired);
        adapter.poll();
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::AirPlayCantPlay {
                speaker: "Loft".to_owned(),
                problem: ui_model::AirPlayProblem::StillNeedsCode,
            }]
        );
        adapter.dismiss_all_notices();
        fake.take_calls();

        fake.gone(&loft);
        adapter.poll();
        fake.appear(&loft);
        adapter.poll();
        assert!(!speaker_of(&adapter, &id).enabled);
        assert!(
            !fake
                .take_calls()
                .iter()
                .any(|call| matches!(call, Call::Add { .. }))
        );
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));

        adapter.set_speaker_enabled(&id, true);
        assert!(speaker_of(&adapter, &id).enabled, "the user's switch-on");
    }

    // covers: S223
    #[test]
    fn a_phone_recall_turns_a_refused_speaker_off_again_with_its_notice() {
        for way in ["preset", "zone", "row"] {
            let mut audio = MockBackend::empty();
            audio.connect_output(SPEAKERS, "Speakers");
            let fake = FakeAirPlay::new();
            audio.set_airplay(fake.link(), None);
            let kitchen = device(1, "Kitchen", OPEN_TXT);
            fake.appear(&kitchen);
            let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
            adapter.poll();
            let id = ap(&kitchen);
            adapter.set_auto_connect(&id, true);
            fake.gone(&kitchen);
            adapter.poll();
            fake.appear(&kitchen);
            adapter.poll();
            fake.fail(&kitchen, ErrorKind::PairingRequired);
            adapter.poll();
            let refusal = messages(&adapter);
            assert_eq!(refusal.len(), 1, "{refusal:?}");
            assert!(speaker_of(&adapter, &id).refused_for_code, "{way}");
            adapter.dismiss_all_notices();
            adapter.restore(Settings {
                speaker_zones: vec![zone(vec![key(SPEAKERS), id.clone()])],
                speaker_presets: vec![saved_preset(&[(key(SPEAKERS), None), (id.clone(), None)])],
                ..Settings::default()
            });
            adapter.poll();
            fake.take_calls();

            match way {
                "preset" => adapter.recall_preset_from_phone("preset:1", &[]),
                "zone" => adapter.toggle_zone_from_phone("zone:1", &[]),
                _ => adapter.set_speaker_enabled_from_phone(&id, true),
            }
            adapter.poll();
            assert_eq!(enabled(&adapter, SPEAKERS), way != "row", "{way}");
            assert!(!speaker_of(&adapter, &id).enabled, "{way}");
            assert!(
                !fake
                    .take_calls()
                    .iter()
                    .any(|call| matches!(call, Call::Add { .. })),
                "{way}"
            );
            // Its own notice after a preset too, since that says why (S266).
            assert!(messages(&adapter).contains(&refusal[0]), "{way}");
        }
    }

    // covers: S223
    #[test]
    fn a_password_speaker_reset_while_it_plays_stays_off_until_turned_on_at_the_pc() {
        use crate::audio::pairings::tests::homekit;

        let study = airplay2_flagged(2, "Study", 0x80);
        let id = ap(&study);
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        let fake = with_stored_credentials(&mut audio, &study);
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        adapter.poll();
        adapter.set_speaker_enabled(&id, true);
        fake.fail(&study, ErrorKind::PairingRequired);
        adapter.poll();
        adapter.submit_password(&id, "hunter2");
        fake.pairing(&study, PairingEvent::HomeKitPaired(homekit(0x44)));
        fake.state(&study, AirPlayState::Playing);
        adapter.poll();
        assert!(speaker_of(&adapter, &id).enabled);

        // Its owner resets it.
        fake.fail(&study, ErrorKind::PairingRequired);
        adapter.poll();
        assert!(speaker_of(&adapter, &id).refused_for_code);
        fake.take_calls();
        adapter.set_speaker_enabled_from_phone(&id, true);
        adapter.poll();
        assert!(!speaker_of(&adapter, &id).enabled);
        assert!(
            !fake
                .take_calls()
                .iter()
                .any(|call| matches!(call, Call::Add { .. })),
            "no session starts"
        );

        adapter.set_speaker_enabled(&id, true);
        fake.fail(&study, ErrorKind::PairingRequired);
        adapter.poll();
        assert_eq!(adapter.snapshot().password_prompt, None, "typed once");
        assert!(starts_a_pairing(&fake.take_calls()));
    }

    /// Study switched on by the user, with its password prompt open.
    fn study_asks(adapter: &mut AudioAdapter<MockBackend>, fake: &FakeAirPlay, study: &Device) {
        adapter.set_speaker_enabled(&ap(study), true);
        let state = adapter.snapshot();
        assert_eq!(
            state.password_prompt,
            Some(PasswordPrompt {
                speaker_id: ap(study),
                name: "Study".to_owned(),
                wrong: false,
            })
        );
        assert!(state.speaker(&ap(study)).unwrap().enabled);
        assert!(!state.running);
        assert!(fake.take_calls().is_empty(), "nothing connects before it");
        assert!(messages(adapter).is_empty());
    }

    // covers: S228
    #[test]
    fn the_password_prompt_names_a_renamed_speaker_by_its_new_name() {
        let (mut adapter, _fake, _, study) = airplay_adapter();
        adapter.poll();
        adapter.rename_speaker(&ap(&study), "Office");
        adapter.set_speaker_enabled(&ap(&study), true);
        assert_eq!(adapter.snapshot().password_prompt.unwrap().name, "Office");
    }

    // covers: S223
    #[test]
    fn a_password_speaker_asks_for_its_password_and_plays_with_it() {
        let (mut adapter, fake, _, study) = airplay_adapter();
        study_asks(&mut adapter, &fake, &study);
        adapter.submit_password(&ap(&study), "hunter2");
        let state = adapter.snapshot();
        assert_eq!(state.password_prompt, None);
        let row = state.speaker(&ap(&study)).unwrap();
        assert!(row.enabled);
        assert_eq!(row.availability, Availability::Open);
        assert!(state.running, "switched on, it streams");
        assert!(
            fake.take_calls()
                .contains(&Call::Password(id_of(&study), "hunter2".to_owned())),
            "the password reaches the sender"
        );
    }

    // covers: S223
    #[test]
    fn a_wrong_password_asks_again_and_cancel_leaves_the_speaker_off() {
        let (mut adapter, fake, _, study) = airplay_adapter();
        study_asks(&mut adapter, &fake, &study);
        adapter.submit_password(&ap(&study), "hunter1");
        fake.fail(&study, ErrorKind::WrongPassword);
        adapter.poll();
        let prompt = adapter.snapshot().password_prompt.expect("asked again");
        assert!(prompt.wrong);
        assert!(messages(&adapter).is_empty(), "the prompt says so");

        adapter.cancel_password(&ap(&study));
        let state = adapter.snapshot();
        assert_eq!(state.password_prompt, None);
        assert!(!state.speaker(&ap(&study)).unwrap().enabled);
        assert!(!state.running, "nothing else is on");
        assert!(messages(&adapter).is_empty(), "no notice for a cancel");
    }

    // covers: S223
    #[test]
    fn a_password_changed_on_the_speaker_prompts_on_the_next_switch_on() {
        let (mut adapter, fake, _, study) = airplay_adapter();
        study_asks(&mut adapter, &fake, &study);
        adapter.submit_password(&ap(&study), "hunter2");
        fake.state(&study, AirPlayState::Playing);
        adapter.poll();
        adapter.set_speaker_enabled(&ap(&study), false);
        adapter.set_speaker_enabled(&ap(&study), true);
        assert_eq!(adapter.snapshot().password_prompt, None, "kept this run");
        fake.fail(&study, ErrorKind::WrongPassword);
        adapter.poll();
        let prompt = adapter.snapshot().password_prompt.expect("asked again");
        assert!(prompt.wrong, "says the old one was turned down");
        assert!(messages(&adapter).is_empty());
    }

    // covers: S223
    #[test]
    fn a_password_discovery_didnt_announce_prompts_on_the_first_switch_on() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.fail(&kitchen, ErrorKind::PasswordRequired);
        adapter.poll();
        let prompt = adapter.snapshot().password_prompt.expect("asked at once");
        assert!(!prompt.wrong);
        assert!(messages(&adapter).is_empty());
    }

    fn shown(adapter: &AudioAdapter<MockBackend>, device: &Device) -> String {
        format!("{:?}", state_of(adapter, &ap(device)))
    }

    // covers: S223, S285
    #[test]
    fn a_password_speaker_switched_on_stays_on_and_waits_while_its_prompt_is_open() {
        let (mut adapter, fake, kitchen, study) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();

        adapter.set_speaker_enabled(&ap(&study), true);
        assert!(adapter.snapshot().password_prompt.is_some());
        assert_eq!(shown(&adapter, &study), "Waiting(ForPassword)");
        assert_eq!(shown(&adapter, &kitchen), "Playing");
        adapter.cancel_password(&ap(&study));
        assert_eq!(shown(&adapter, &study), "Off");
        assert_eq!(shown(&adapter, &kitchen), "Playing");

        adapter.set_speaker_enabled(&ap(&study), true);
        adapter.submit_password(&ap(&study), "hunter1");
        fake.fail(&study, ErrorKind::WrongPassword);
        adapter.poll();
        assert!(
            adapter
                .snapshot()
                .password_prompt
                .expect("asked again")
                .wrong
        );
        assert_eq!(shown(&adapter, &study), "Waiting(ForPassword)");
        adapter.cancel_password(&ap(&study));
        assert_eq!(shown(&adapter, &study), "Off");
        assert_eq!(shown(&adapter, &kitchen), "Playing");

        adapter.set_speaker_enabled(&ap(&study), true);
        adapter.submit_password(&ap(&study), "hunter2");
        fake.state(&study, AirPlayState::Playing);
        adapter.poll();
        assert_eq!(adapter.snapshot().password_prompt, None);
        assert_eq!(shown(&adapter, &study), "Playing");
        assert!(
            fake.take_calls()
                .contains(&Call::Password(id_of(&study), "hunter2".to_owned()))
        );
        assert!(messages(&adapter).is_empty());
    }

    // covers: S223, S285
    #[test]
    fn an_apple_tv_switched_on_stays_on_and_waits_while_its_pin_prompt_is_open() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        let tv = device(6, "Den TV", APPLE_TV_TXT);
        fake.appear(&tv);
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();

        adapter.set_speaker_enabled(&ap(&tv), true);
        fake.pairing(&tv, PairingEvent::PinRequested);
        adapter.poll();
        assert!(adapter.snapshot().pin_prompt.is_some());
        assert_eq!(shown(&adapter, &tv), "Waiting(ForPin)");
        assert_eq!(shown(&adapter, &kitchen), "Playing");
        adapter.cancel_pairing(&ap(&tv));
        fake.pairing(&tv, PairingEvent::Stopped);
        adapter.poll();
        assert_eq!(shown(&adapter, &tv), "Off");
        assert_eq!(shown(&adapter, &kitchen), "Playing");

        adapter.set_speaker_enabled(&ap(&tv), true);
        fake.pairing(&tv, PairingEvent::PinRequested);
        adapter.poll();
        assert_eq!(shown(&adapter, &tv), "Waiting(ForPin)");
        adapter.submit_pin(&ap(&tv), "4821");
        fake.pairing(
            &tv,
            PairingEvent::Paired(credentials("0123456789ABCDEF", 0x11)),
        );
        adapter.poll();
        fake.state(&tv, AirPlayState::Playing);
        adapter.poll();
        assert_eq!(adapter.snapshot().pin_prompt, None);
        assert_eq!(shown(&adapter, &tv), "Playing");
        assert_eq!(shown(&adapter, &kitchen), "Playing");
        assert!(messages(&adapter).is_empty());
    }

    // covers: S223
    #[test]
    fn cancelling_the_pin_prompt_of_the_only_speaker_left_stops_streaming() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        let tv = device(6, "Den TV", APPLE_TV_TXT);
        fake.appear(&tv);
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        adapter.set_speaker_enabled(&ap(&tv), true);
        fake.pairing(&tv, PairingEvent::PinRequested);
        adapter.poll();
        adapter.set_speaker_enabled(&ap(&kitchen), false);
        assert!(adapter.snapshot().running, "the waiting TV still counts");

        adapter.cancel_pairing(&ap(&tv));
        fake.pairing(&tv, PairingEvent::Stopped);
        adapter.poll();
        assert_eq!(shown(&adapter, &tv), "Off");
        assert!(!adapter.snapshot().running);
    }

    // covers: S349
    #[test]
    fn auto_connect_never_asks_for_a_password() {
        let (mut adapter, fake, _, study) = airplay_adapter();
        adapter.set_auto_connect(&ap(&study), true);
        fake.gone(&study);
        adapter.poll();
        fake.appear(&study);
        adapter.poll();
        let state = adapter.snapshot();
        assert_eq!(state.password_prompt, None);
        assert!(!state.speaker(&ap(&study)).unwrap().enabled);
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::AirPlayCantPlay {
                speaker: "Study".to_owned(),
                problem: ui_model::AirPlayProblem::NeedsPassword,
            }]
        );
    }

    /// Each way a speaker asks for a password or a code: in its listing
    /// (`true`), or only by the error its first session ends with.
    fn asking_speakers() -> [(Device, bool, ErrorKind); 4] {
        let password = ErrorKind::PasswordRequired;
        let code = ErrorKind::PairingRequired;
        [
            (device(2, "Study", PASSWORD_TXT), true, password),
            (device(2, "Study", OPEN_TXT), false, password),
            (airplay2_tv(9, "Loft"), true, code),
            (airplay2_device(9, "Loft", false), false, code),
        ]
    }

    /// An adapter that streams to the PC's speakers, with `speaker` listed.
    fn streaming_beside(speaker: &Device) -> (AudioAdapter<MockBackend>, FakeAirPlay) {
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        let fake = FakeAirPlay::new();
        fake.set_airplay2(true);
        audio.set_airplay(fake.link(), None);
        fake.appear(speaker);
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        adapter.poll();
        turn_on(&mut adapter, SPEAKERS);
        (adapter, fake)
    }

    fn asks(adapter: &AudioAdapter<MockBackend>) -> bool {
        let state = adapter.snapshot();
        state.password_prompt.is_some() || state.pin_prompt.is_some()
    }

    /// The user switches `speaker` on, and it asks; one that doesn't
    /// announce it asks once a retry reached it.
    fn switched_on_it_asks(
        adapter: &mut AudioAdapter<MockBackend>,
        fake: &FakeAirPlay,
        (speaker, announced, kind): &(Device, bool, ErrorKind),
    ) {
        adapter.set_speaker_enabled(&ap(speaker), true);
        if !announced {
            fake.fail(speaker, ErrorKind::Unreachable);
            fake.fail(speaker, *kind);
            adapter.poll();
        }
        if *kind == ErrorKind::PairingRequired {
            fake.pairing(speaker, PairingEvent::PinRequested);
            adapter.poll();
        }
        assert!(asks(adapter), "{} {announced} {kind:?}", speaker.name);
    }

    /// The user cancels what `speaker` asks for, while it still answers.
    fn cancel_prompt_of(
        adapter: &mut AudioAdapter<MockBackend>,
        fake: &FakeAirPlay,
        speaker: &Device,
    ) {
        if adapter.snapshot().pin_prompt.is_some() {
            adapter.cancel_pairing(&ap(speaker));
            fake.pairing(speaker, PairingEvent::PinRequested);
            fake.pairing(speaker, PairingEvent::Stopped);
        } else {
            adapter.cancel_password(&ap(speaker));
        }
        adapter.poll();
        fake.take_calls();
    }

    /// Whether a session or pairing started among `calls`.
    fn reaches_out(calls: &[Call]) -> bool {
        starts_a_pairing(calls)
            || calls
                .iter()
                .any(|call| matches!(call, Call::Add { .. } | Call::AddTarget { .. }))
    }

    type AfterCancel = fn(&mut AudioAdapter<MockBackend>, &FakeAirPlay, &Device, ErrorKind);

    /// What can happen to a speaker without the user.
    const AFTER_CANCEL: [(&str, AfterCancel); 6] = [
        ("listed again", |_, fake, speaker, _| fake.change(speaker)),
        ("gone and back", |adapter, fake, speaker, _| {
            fake.gone(speaker);
            adapter.poll();
            fake.appear(speaker);
        }),
        ("back at another address", |adapter, fake, speaker, _| {
            use audiosync_airplay::discovery::ScopedAddr;

            let mut moved = speaker.clone();
            for endpoint in [&mut moved.raop, &mut moved.airplay].into_iter().flatten() {
                endpoint.addresses = vec![ScopedAddr::new("192.0.2.77".parse().unwrap())];
            }
            fake.change(&moved);
            adapter.poll();
            fake.gone(speaker);
            adapter.poll();
            fake.appear(&moved);
        }),
        ("a retry fails", |_, fake, speaker, _| {
            fake.lose(speaker, ErrorKind::Unreachable);
        }),
        ("a late answer", |_, fake, speaker, kind| {
            fake.fail(speaker, kind);
        }),
        ("streaming stops and starts", |adapter, _, _, _| {
            adapter.set_running(false);
            adapter.poll();
            adapter.set_running(true);
        }),
    ];

    /// What goes wrong after a Cancel, by the way the speaker asks and what
    /// happens then, for a speaker `marked` auto-connect or not.
    fn wrong_after_cancel(marked: bool) -> Vec<String> {
        let mut wrong = Vec::new();
        for asking in asking_speakers() {
            let (speaker, announced, kind) = &asking;
            for (order, happens) in AFTER_CANCEL {
                let (mut adapter, fake) = streaming_beside(speaker);
                let id = ap(speaker);
                adapter.set_auto_connect(&id, marked);
                switched_on_it_asks(&mut adapter, &fake, &asking);
                cancel_prompt_of(&mut adapter, &fake, speaker);
                assert!(!speaker_of(&adapter, &id).enabled);
                assert!(messages(&adapter).is_empty(), "no notice for a cancel");

                for _ in 0..2 {
                    happens(&mut adapter, &fake, speaker, *kind);
                    adapter.poll();
                    let on = speaker_of(&adapter, &id).enabled;
                    let reached = reaches_out(&fake.take_calls());
                    if on {
                        fake.fail(speaker, *kind);
                        adapter.poll();
                    }
                    let asked = asks(&adapter);
                    let notices = messages(&adapter);
                    adapter.dismiss_all_notices();
                    if on || reached || asked || !notices.is_empty() {
                        wrong.push(format!(
                            "{kind:?}, announced {announced}, {order}: on {on}, reached {reached}, asked {asked}, {notices:?}"
                        ));
                    }
                }

                switched_on_it_asks(&mut adapter, &fake, &asking);
                cancel_prompt_of(&mut adapter, &fake, speaker);
                assert!(!asks(&adapter), "asked once: {kind:?} {order}");
            }
        }
        wrong
    }

    // covers: S520
    #[test]
    fn a_speaker_whose_prompt_was_cancelled_stays_off_until_turned_on() {
        let wrong = wrong_after_cancel(false);
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    // covers: S520
    #[test]
    fn auto_connect_leaves_a_speaker_off_whose_prompt_was_cancelled() {
        let wrong = wrong_after_cancel(true);
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The stereo pair of Left and Right, marked auto-connect and switched on
    /// by the user, who cancelled the password Right asked for.
    fn pair_cancelled() -> (AudioAdapter<MockBackend>, FakeAirPlay) {
        let (mut adapter, fake, _) = airplay2_adapter(true);
        pair_appears(&fake);
        turn_on(&mut adapter, SPEAKERS);
        adapter.poll();
        let id = "ap:pair:5f0c";
        adapter.set_auto_connect(id, true);
        adapter.set_speaker_enabled(id, true);
        let (_, _, right) = crate::audio::airplay::tests::stereo_pair();
        fake.fail(&right, ErrorKind::PasswordRequired);
        adapter.poll();
        adapter.cancel_password(&ap(&right));
        assert!(!speaker_of(&adapter, id).enabled);
        fake.take_calls();
        (adapter, fake)
    }

    fn pair_appears(fake: &FakeAirPlay) {
        let (pair, left, right) = crate::audio::airplay::tests::stereo_pair();
        fake.appear_in(&left, &pair);
        fake.appear_in(&right, &pair);
        fake.target(&pair);
    }

    fn pair_goes(fake: &FakeAirPlay) {
        let (pair, left, right) = crate::audio::airplay::tests::stereo_pair();
        fake.target_gone(&pair);
        fake.gone(&left);
        fake.gone(&right);
    }

    // covers: S520, P176
    #[test]
    fn a_member_split_from_a_pair_turned_on_after_a_cancel_is_free_for_auto_connect() {
        let (mut adapter, fake) = pair_cancelled();
        adapter.set_speaker_enabled("ap:pair:5f0c", true);
        adapter.set_speaker_enabled("ap:pair:5f0c", false);
        pair_goes(&fake);
        adapter.poll();
        let (_, _, right) = crate::audio::airplay::tests::stereo_pair();
        adapter.set_auto_connect(&ap(&right), true);
        fake.appear(&right);
        adapter.poll();
        assert!(!speaker_of(&adapter, &ap(&right)).refused_for_code);
        assert!(speaker_of(&adapter, &ap(&right)).enabled);
    }

    // covers: S520, S349
    #[test]
    fn a_speaker_hidden_while_its_prompt_is_open_is_free_once_shown_again() {
        for asking in asking_speakers() {
            let (speaker, announced, kind) = &asking;
            let (mut adapter, fake) = streaming_beside(speaker);
            let id = ap(speaker);
            switched_on_it_asks(&mut adapter, &fake, &asking);
            adapter.hide_speaker(&id, "AirPlay");
            assert!(!asks(&adapter));
            adapter.unhide_speaker(&id);
            assert!(
                !speaker_of(&adapter, &id).refused_for_code,
                "{kind:?}, announced {announced}"
            );
        }
    }

    // covers: S520, P176
    #[test]
    fn auto_connect_leaves_a_pair_off_whose_members_prompt_was_cancelled() {
        let (mut adapter, fake) = pair_cancelled();
        let id = "ap:pair:5f0c";
        pair_goes(&fake);
        adapter.poll();
        pair_appears(&fake);
        adapter.poll();
        assert!(!speaker_of(&adapter, id).enabled);
        assert!(!reaches_out(&fake.take_calls()), "Left stays silent");
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));

        adapter.set_speaker_enabled(id, true);
        assert!(speaker_of(&adapter, id).enabled, "the user's switch-on");
    }

    // covers: S222, S223, S349
    #[test]
    fn a_speaker_saved_on_that_now_asks_for_a_pin_goes_off_with_a_notice_at_a_launch() {
        let dir = test_dir("adapter-saved-on-asks-pin");
        let path = dir.join(settings::FILE_NAME);
        let launch_with = |tv: &Device| {
            let fake = FakeAirPlay::new();
            fake.set_airplay2(true);
            let mut audio = launch_audio();
            audio.set_airplay(fake.link(), None);
            fake.appear(tv);
            (audio, fake)
        };
        let (audio, _fake) = launch_with(&airplay2_device(9, "Loft", false));
        let mut adapter = launch(audio, &path);
        adapter.poll();
        let id = ap(&airplay2_tv(9, "Loft"));
        adapter.set_speaker_enabled(&id, true);
        adapter.set_auto_connect(&id, true);
        assert!(adapter.snapshot().speaker(&id).unwrap().enabled);
        adapter.save_settings();
        drop(adapter);

        // The TV asks for a PIN now, and this app was never paired with it.
        let (audio, fake) = launch_with(&airplay2_tv(9, "Loft"));
        let mut adapter = launch(audio, &path);
        adapter.poll();
        adapter.poll();
        let state = adapter.snapshot();
        assert_eq!(state.pin_prompt, None, "no prompt opens by itself");
        assert!(
            !fake
                .take_calls()
                .iter()
                .any(|call| matches!(call, Call::StartPairing(_))),
            "auto-connect never pairs"
        );
        assert!(!state.speaker(&id).unwrap().enabled, "never on and silent");
        assert!(!state.running, "nothing else is on");
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::AirPlayCantPlay {
                speaker: "Loft".to_owned(),
                problem: ui_model::AirPlayProblem::NeedsPin,
            }]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S222, S349
    #[test]
    fn a_speaker_saved_on_that_now_asks_for_a_password_goes_off_with_a_notice_at_a_launch() {
        let dir = test_dir("adapter-saved-on-asks-password");
        let path = dir.join(settings::FILE_NAME);
        let launch_with = |study: &Device| {
            let fake = FakeAirPlay::new();
            let mut audio = launch_audio();
            audio.set_airplay(fake.link(), None);
            fake.appear(study);
            (audio, fake)
        };
        let (audio, _fake) = launch_with(&device(2, "Study", OPEN_TXT));
        let mut adapter = launch(audio, &path);
        adapter.poll();
        let id = ap(&device(2, "Study", PASSWORD_TXT));
        adapter.set_speaker_enabled(&id, true);
        adapter.set_auto_connect(&id, true);
        assert!(adapter.snapshot().speaker(&id).unwrap().enabled);
        adapter.save_settings();
        drop(adapter);

        // It asks for a password now, which this run was never given.
        let (audio, _fake) = launch_with(&device(2, "Study", PASSWORD_TXT));
        let mut adapter = launch(audio, &path);
        adapter.poll();
        adapter.poll();
        let state = adapter.snapshot();
        assert_eq!(state.password_prompt, None, "no prompt opens by itself");
        assert!(!state.speaker(&id).unwrap().enabled, "never on and silent");
        assert!(!state.running, "nothing else is on");
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::AirPlayCantPlay {
                speaker: "Study".to_owned(),
                problem: ui_model::AirPlayProblem::NeedsPassword,
            }]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S222
    #[test]
    fn airplay_errors_become_notices() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        fake.lose(&kitchen, ErrorKind::Unreachable);
        assert!(adapter.poll());
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::AirPlayRetrying {
                speaker: "Kitchen".to_owned(),
                problem: ui_model::AirPlayProblem::NotResponding,
            }]
        );
        assert!(adapter.snapshot().speaker(&ap(&kitchen)).unwrap().enabled);
        // It plays again: the notice goes.
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        assert!(messages(&adapter).is_empty());
        // One that needs the user is turned off, and streaming stops with it.
        fake.fail(&kitchen, ErrorKind::PairingRequired);
        adapter.poll();
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::AirPlayCantPlay {
                speaker: "Kitchen".to_owned(),
                problem: ui_model::AirPlayProblem::NotAccepted,
            }]
        );
        assert!(!adapter.snapshot().speaker(&ap(&kitchen)).unwrap().enabled);
        assert!(!adapter.snapshot().running);
    }

    // covers: S222
    #[test]
    fn a_retrying_airplay_speaker_row_says_reconnecting_until_it_plays() {
        let reconnecting = SpeakerState::Waiting(ui_model::Waiting::Reconnecting);
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Playing);
        fake.lose(&kitchen, ErrorKind::Unreachable);
        adapter.poll();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), reconnecting);
        // The row keeps saying so after the notice is dismissed.
        adapter.dismiss_all_notices();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), reconnecting);
        // It plays again.
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Playing);
        // Retrying, then turned off: off, and turned on again a new attempt.
        fake.lose(&kitchen, ErrorKind::Unreachable);
        adapter.poll();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), reconnecting);
        adapter.set_speaker_enabled(&ap(&kitchen), false);
        assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Off);
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Playing);
        // Streaming stopped and started again: no stale wait either.
        fake.lose(&kitchen, ErrorKind::Unreachable);
        adapter.poll();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), reconnecting);
        adapter.set_running(false);
        adapter.set_running(true);
        assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Playing);
    }

    // covers: S482
    #[test]
    fn a_taken_airplay_speaker_row_says_so_instead_of_reconnecting_until_the_core_takes_it_back() {
        let taken = SpeakerState::Waiting(ui_model::Waiting::Taken);
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        fake.lose(&kitchen, ErrorKind::Unreachable);
        adapter.poll();
        let kitchen_id = id_of(&kitchen);
        adapter.handle(BackendEvent::SpeakersTaken {
            ids: BTreeSet::from([kitchen_id]),
        });
        assert_eq!(state_of(&adapter, &ap(&kitchen)), taken);
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        adapter.handle(BackendEvent::SpeakersTaken {
            ids: BTreeSet::new(),
        });
        assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Playing);
    }

    /// Kitchen on in zone "Lounge", streaming, then taken by another sender.
    fn taken_in_a_zone() -> (AudioAdapter<MockBackend>, FakeAirPlay, Device) {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        adapter.add_zone("Lounge", &[ap(&kitchen)]);
        fake.push(SenderEvent::Speaker {
            key: kitchen.key.clone(),
            event: audiosync_airplay::sender::SpeakerEvent::Takeover(
                audiosync_airplay::takeover::TakeoverReport::Taken { group: None },
            ),
        });
        adapter.poll();
        adapter.poll();
        let taken = SpeakerState::Waiting(ui_model::Waiting::Taken);
        assert_eq!(state_of(&adapter, &ap(&kitchen)), taken);
        (adapter, fake, kitchen)
    }

    // covers: S482
    #[test]
    fn a_zone_click_picks_its_taken_airplay_member_again() {
        let (mut adapter, fake, kitchen) = taken_in_a_zone();
        adapter.set_running(false);
        fake.take_calls();
        adapter.toggle_zone("zone:1");
        adapter.poll();
        adapter.poll();
        assert!(adapter.snapshot().running);
        let added = fake
            .take_calls()
            .iter()
            .any(|call| matches!(call, Call::Add { id, .. } if *id == id_of(&kitchen)));
        assert!(added, "the click starts it again");
        assert_ne!(
            state_of(&adapter, &ap(&kitchen)),
            SpeakerState::Waiting(ui_model::Waiting::Taken)
        );
    }

    // covers: S246, S482
    #[test]
    fn only_this_speaker_and_a_preset_pick_a_taken_airplay_speaker_again_while_streaming() {
        for with_a_preset in [false, true] {
            let (mut adapter, fake, kitchen) = taken_in_a_zone();
            adapter.save_preset("Evening").expect("saved");
            let preset = adapter.snapshot().presets[0].id.clone();
            fake.take_calls();
            if with_a_preset {
                Backend::recall_preset(&mut adapter, &preset);
            } else {
                adapter.only_this_speaker(&ap(&kitchen));
            }
            adapter.poll();
            adapter.poll();
            let added = fake
                .take_calls()
                .iter()
                .any(|call| matches!(call, Call::Add { id, .. } if *id == id_of(&kitchen)));
            assert!(added, "with a preset: {with_a_preset}");
            assert_ne!(
                state_of(&adapter, &ap(&kitchen)),
                SpeakerState::Waiting(ui_model::Waiting::Taken)
            );
        }
    }

    // Only the user's click picks it again (S482): not auto-connect when it
    // appears again, nor a wake.
    // covers: S482
    #[test]
    fn neither_auto_connect_nor_a_wake_picks_a_taken_airplay_speaker_again() {
        let taken = SpeakerState::Waiting(ui_model::Waiting::Taken);
        let (mut adapter, fake, kitchen) = taken_in_a_zone();
        adapter.set_auto_connect(&ap(&kitchen), true);
        fake.gone(&kitchen);
        adapter.poll();
        fake.appear(&kitchen);
        adapter.poll();
        adapter.poll();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), taken, "auto-connect");
        adapter
            .audio_mut()
            .notify_power(crate::audio::controller::PowerNotice::Suspend);
        adapter.poll();
        adapter
            .audio_mut()
            .notify_power(crate::audio::controller::PowerNotice::Resume);
        adapter.poll();
        adapter.poll();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), taken, "a wake");
    }

    // Mac sitting 29 Oct: a receiver killed mid-stream sat plain on, with no
    // notice, for over a minute.
    // covers: S222
    #[test]
    fn a_lost_airplay_speaker_says_reconnecting_from_its_second_failed_retry() {
        let reconnecting = SpeakerState::Waiting(ui_model::Waiting::Reconnecting);
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        // The loss and the retry at 1 s fail quietly.
        for _ in 0..2 {
            fake.fail(&kitchen, ErrorKind::Unreachable);
            adapter.poll();
            assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Playing);
            assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        }
        // The retry at 3 s fails too.
        fake.fail(&kitchen, ErrorKind::Unreachable);
        adapter.poll();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), reconnecting);
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::AirPlayRetrying {
                speaker: "Kitchen".to_owned(),
                problem: ui_model::AirPlayProblem::NotResponding,
            }]
        );
        // The first retry that works clears both.
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Playing);
        assert!(messages(&adapter).is_empty());
        // A blip healed by its first retry, then a loss: counted anew.
        fake.fail(&kitchen, ErrorKind::Unreachable);
        adapter.poll();
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        for _ in 0..2 {
            fake.fail(&kitchen, ErrorKind::Unreachable);
            adapter.poll();
        }
        assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Playing);
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S222
    #[test]
    fn the_reconnecting_notice_is_posted_once_and_goes_when_nothing_retries_the_speaker() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        fake.lose(&kitchen, ErrorKind::Unreachable);
        adapter.poll();
        adapter.dismiss_all_notices();
        // Dismissed, it stays so through later failed retries.
        fake.fail(&kitchen, ErrorKind::Unreachable);
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        // Switched off.
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        fake.lose(&kitchen, ErrorKind::Unreachable);
        adapter.poll();
        assert_eq!(messages(&adapter).len(), 1);
        adapter.set_speaker_enabled(&ap(&kitchen), false);
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        // Streaming stopped.
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        fake.lose(&kitchen, ErrorKind::Unreachable);
        adapter.poll();
        assert_eq!(messages(&adapter).len(), 1);
        adapter.set_running(false);
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S222
    #[test]
    fn an_airplay_speaker_auto_connect_brings_back_to_play_clears_the_notice_that_turned_it_off() {
        use audiosync_airplay::error::UnsupportedReason;

        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_auto_connect(&ap(&kitchen), true);
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.fail(&kitchen, ErrorKind::Unsupported(UnsupportedReason::Timing));
        adapter.poll();
        assert!(!adapter.is_airplay_enabled(&id_of(&kitchen)));
        assert_eq!(messages(&adapter).len(), 1, "off for PTP timing");
        fake.gone(&kitchen);
        adapter.poll();
        fake.appear(&kitchen);
        adapter.poll();
        assert!(adapter.is_airplay_enabled(&id_of(&kitchen)), "auto-connect");
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: P215, S222
    #[test]
    fn a_reconnecting_airplay_speaker_is_off_the_network_once_its_records_lapse() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        for _ in 0..3 {
            fake.fail(&kitchen, ErrorKind::Unreachable);
            adapter.poll();
        }
        assert_eq!(messages(&adapter).len(), 1);
        fake.state(&kitchen, AirPlayState::Unannounced);
        adapter.poll();
        assert_eq!(
            state_of(&adapter, &ap(&kitchen)),
            SpeakerState::Waiting(ui_model::Waiting::NotOnNetwork)
        );
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S285
    #[test]
    fn a_speaker_waiting_for_the_airplay2_slot_says_so_not_reconnecting() {
        use audiosync_airplay::error::UnsupportedReason;

        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.fail(
            &kitchen,
            ErrorKind::Unsupported(UnsupportedReason::TooManyAirPlay2Sessions),
        );
        adapter.poll();
        assert_eq!(
            state_of(&adapter, &ap(&kitchen)),
            SpeakerState::Waiting(ui_model::Waiting::ForAirPlay2Slot)
        );
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Playing);
    }

    // covers: S285
    #[test]
    fn a_waiting_speaker_drops_its_wait_once_the_sender_starts_it() {
        use audiosync_airplay::error::UnsupportedReason;

        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.fail(
            &kitchen,
            ErrorKind::Unsupported(UnsupportedReason::TooManyAirPlay2Sessions),
        );
        fake.state(&kitchen, AirPlayState::Failed);
        adapter.poll();
        assert_eq!(
            state_of(&adapter, &ap(&kitchen)),
            SpeakerState::Waiting(ui_model::Waiting::ForAirPlay2Slot)
        );
        assert_eq!(messages(&adapter).len(), 1);
        fake.state(&kitchen, AirPlayState::Connecting);
        adapter.poll();
        assert!(
            !matches!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Waiting(_)),
            "{:?}",
            state_of(&adapter, &ap(&kitchen))
        );
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S285, S222
    #[test]
    fn a_speaker_lost_after_its_wait_keeps_its_reconnecting_label() {
        use audiosync_airplay::error::UnsupportedReason;

        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.fail(
            &kitchen,
            ErrorKind::Unsupported(UnsupportedReason::TooManyAirPlay2Sessions),
        );
        fake.state(&kitchen, AirPlayState::Failed);
        adapter.poll();
        fake.lose(&kitchen, ErrorKind::Unreachable);
        fake.state(
            &kitchen,
            AirPlayState::Retrying {
                at: std::time::Instant::now(),
            },
        );
        adapter.poll();
        assert_eq!(
            state_of(&adapter, &ap(&kitchen)),
            SpeakerState::Waiting(ui_model::Waiting::Reconnecting)
        );
        assert_eq!(messages(&adapter).len(), 1);
    }

    /// [`airplay_adapter`] with Kitchen and a second open speaker, Den, on
    /// and playing.
    fn two_playing() -> (AudioAdapter<MockBackend>, FakeAirPlay, Device, Device) {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        let den = device(3, "Den", OPEN_TXT);
        fake.appear(&den);
        adapter.poll();
        for speaker in [&kitchen, &den] {
            adapter.set_speaker_enabled(&ap(speaker), true);
            fake.state(speaker, AirPlayState::Playing);
        }
        adapter.poll();
        (adapter, fake, kitchen, den)
    }

    // covers: S285
    #[test]
    fn every_airplay_2_speaker_switched_on_plays_and_only_a_17th_or_one_needing_ptp_on_another_network_waits()
     {
        use audiosync_airplay::error::UnsupportedReason;

        let (mut adapter, fake, kitchen, den) = two_playing();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Playing);
        assert_eq!(state_of(&adapter, &ap(&den)), SpeakerState::Playing);
        fake.fail(
            &den,
            ErrorKind::Unsupported(UnsupportedReason::PtpOtherNetwork),
        );
        adapter.poll();
        assert_eq!(
            state_of(&adapter, &ap(&den)),
            SpeakerState::Waiting(ui_model::Waiting::ForPtp)
        );
        assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Playing);
        fake.fail(
            &kitchen,
            ErrorKind::Unsupported(UnsupportedReason::TooManyAirPlay2Sessions),
        );
        adapter.poll();
        assert_eq!(
            state_of(&adapter, &ap(&kitchen)),
            SpeakerState::Waiting(ui_model::Waiting::ForAirPlay2Slot)
        );
        for speaker in [&kitchen, &den] {
            fake.state(speaker, AirPlayState::Connecting);
            fake.state(speaker, AirPlayState::Playing);
        }
        adapter.poll();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Playing);
        assert_eq!(state_of(&adapter, &ap(&den)), SpeakerState::Playing);
    }

    // covers: S285
    #[test]
    fn one_airplay_2_speaker_failing_leaves_the_others_playing() {
        let (mut adapter, fake, kitchen, den) = two_playing();
        fake.lose(&den, ErrorKind::Unreachable);
        adapter.poll();
        assert_ne!(state_of(&adapter, &ap(&den)), SpeakerState::Playing);
        assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Playing);
    }

    // covers: P224
    #[test]
    fn a_speaker_waiting_its_turn_shows_connecting() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        let den = device(3, "Den", OPEN_TXT);
        let porch = device(4, "Porch", OPEN_TXT);
        fake.appear(&den);
        fake.appear(&porch);
        adapter.poll();
        // One burst: Kitchen's connect starts, Den and Porch wait their turn,
        // and the crate reports all three Connecting.
        for speaker in [&kitchen, &den, &porch] {
            adapter.set_speaker_enabled(&ap(speaker), true);
            fake.state(speaker, AirPlayState::Connecting);
        }
        adapter.poll();
        let row = |adapter: &AudioAdapter<MockBackend>, speaker: &Device| {
            let row = adapter.snapshot().speaker(&ap(speaker)).unwrap().clone();
            (state_of(adapter, &ap(speaker)), row.waiting, row.enabled)
        };
        let connecting = (SpeakerState::Playing, None, true);
        assert_eq!(row(&adapter, &kitchen), connecting);
        assert_eq!(row(&adapter, &den), connecting);
        assert_eq!(row(&adapter, &porch), connecting);
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        assert_eq!(row(&adapter, &den), connecting);
        assert_eq!(row(&adapter, &porch), connecting);
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: P215, S222
    #[test]
    fn an_unannounced_airplay_speaker_stays_on_without_a_notice_until_it_plays() {
        let off_network = SpeakerState::Waiting(ui_model::Waiting::NotOnNetwork);
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        // The session drops and its retry finds the records lapsed.
        fake.fail(&kitchen, ErrorKind::Unreachable);
        adapter.poll();
        fake.state(&kitchen, AirPlayState::Unannounced);
        adapter.poll();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), off_network);
        assert!(adapter.snapshot().speaker(&ap(&kitchen)).unwrap().enabled);
        assert!(adapter.snapshot().running);
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        // Announced again: the note goes as its session starts, and it plays.
        fake.state(&kitchen, AirPlayState::Connecting);
        adapter.poll();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Playing);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Playing);
        assert!(messages(&adapter).is_empty());
        // Unannounced before it ever played: the same row, still no notice.
        adapter.set_running(false);
        adapter.set_running(true);
        fake.state(&kitchen, AirPlayState::Unannounced);
        adapter.poll();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), off_network);
        assert!(messages(&adapter).is_empty());
    }

    // Mac sitting 28 Oct: a receiver quit mid-stream lost its row instead
    // of waiting off the network.
    // covers: P215, S222
    #[test]
    fn a_speaker_whose_receiver_is_gone_mid_stream_keeps_its_row_and_its_place_in_the_sender_off_the_network()
     {
        let off_network = SpeakerState::Waiting(ui_model::Waiting::NotOnNetwork);
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        fake.gone(&kitchen);
        fake.fail(&kitchen, ErrorKind::Unreachable);
        adapter.poll();
        fake.state(&kitchen, AirPlayState::Unannounced);
        adapter.poll();
        let calls = fake.take_calls();
        assert!(
            !calls.iter().any(|call| matches!(call, Call::Remove(_))),
            "it left the sender: {calls:?}"
        );
        assert_eq!(state_of(&adapter, &ap(&kitchen)), off_network);
        assert!(adapter.snapshot().speaker(&ap(&kitchen)).unwrap().enabled);
        assert_eq!(adapter.snapshot().active_speakers(), 1, "Streaming to 1");
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));

        fake.appear(&kitchen);
        adapter.poll();
        let calls = fake.take_calls();
        assert!(
            !calls.iter().any(|call| matches!(call, Call::Add { .. })),
            "it joined the sender anew: {calls:?}"
        );
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        assert_eq!(state_of(&adapter, &ap(&kitchen)), SpeakerState::Playing);
    }

    // covers: S222
    #[test]
    fn a_sender_that_stops_running_leaves_a_notice() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        assert!(messages(&adapter).is_empty());
        fake.stop_running();
        adapter.poll();
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::AirPlayStopped],
            "AirPlay must not go silent without a hint"
        );
        // Nothing it listed is there anymore, and the notice comes once.
        assert!(adapter.snapshot().speaker(&ap(&kitchen)).is_none());
        adapter.dismiss_all_notices();
        adapter.poll();
        assert!(messages(&adapter).is_empty());
    }

    // covers: S358
    #[test]
    fn the_ptp_port_clash_leaves_a_notice_until_ptp_binds() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.push(SenderEvent::Speaker {
            key: kitchen.key.clone(),
            event: audiosync_airplay::sender::SpeakerEvent::Warning(
                audiosync_airplay::error::Warning::PtpUnavailable,
            ),
        });
        adapter.poll();
        assert_eq!(messages(&adapter), [NoticeMessage::AirPlayPtpPortsTaken]);
        fake.state(&kitchen, AirPlayState::Connecting);
        fake.push(SenderEvent::Speaker {
            key: kitchen.key.clone(),
            event: audiosync_airplay::sender::SpeakerEvent::PtpOpened,
        });
        adapter.poll();
        assert!(messages(&adapter).is_empty());
    }

    // covers: S358
    #[test]
    fn a_ptp_bind_clears_the_notice_even_if_its_session_never_plays() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.push(SenderEvent::Speaker {
            key: kitchen.key.clone(),
            event: audiosync_airplay::sender::SpeakerEvent::Warning(
                audiosync_airplay::error::Warning::PtpUnavailable,
            ),
        });
        adapter.poll();
        assert_eq!(messages(&adapter), [NoticeMessage::AirPlayPtpPortsTaken]);
        // It binds PTP, then fails before playing; the next session binds
        // with no clash to tell and says nothing about the ports.
        fake.push(SenderEvent::Speaker {
            key: kitchen.key.clone(),
            event: audiosync_airplay::sender::SpeakerEvent::PtpOpened,
        });
        fake.fail(&kitchen, ErrorKind::Unreachable);
        adapter.poll();
        fake.state(&kitchen, AirPlayState::Connecting);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        assert!(
            !messages(&adapter).contains(&NoticeMessage::AirPlayPtpPortsTaken),
            "{:?}",
            messages(&adapter)
        );
    }

    // covers: S358
    #[test]
    fn the_ptp_port_notice_returns_once_per_speaker_refused_while_the_ports_are_taken() {
        use audiosync_airplay::error::{UnsupportedReason, Warning};
        use audiosync_airplay::sender::SpeakerEvent;

        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        let den = device(3, "Den", OPEN_TXT);
        fake.appear(&den);
        adapter.poll();
        let shown = |adapter: &AudioAdapter<MockBackend>| {
            messages(adapter).contains(&NoticeMessage::AirPlayPtpPortsTaken)
        };
        let speaker_event = |device: &Device, event: SpeakerEvent| {
            fake.push(SenderEvent::Speaker {
                key: device.key.clone(),
                event,
            });
        };
        let refuse = |adapter: &mut AudioAdapter<MockBackend>, device: &Device| {
            adapter.set_speaker_enabled(&ap(device), true);
            fake.fail(device, ErrorKind::Unsupported(UnsupportedReason::Timing));
            adapter.poll();
        };
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        speaker_event(&kitchen, SpeakerEvent::Warning(Warning::PtpUnavailable));
        refuse(&mut adapter, &kitchen);
        assert!(shown(&adapter));
        adapter.dismiss_all_notices();
        refuse(&mut adapter, &kitchen);
        assert!(
            !shown(&adapter),
            "the same speaker refused again in one episode raises nothing"
        );
        refuse(&mut adapter, &den);
        assert!(
            shown(&adapter),
            "another speaker refused while the ports are taken brings it back"
        );
        speaker_event(&den, SpeakerEvent::PtpOpened);
        adapter.poll();
        assert!(!shown(&adapter), "the ports bound: the episode ends");
        speaker_event(&den, SpeakerEvent::Warning(Warning::PtpUnavailable));
        adapter.poll();
        assert!(shown(&adapter), "taken again: a new episode");
        adapter.dismiss_all_notices();
        refuse(&mut adapter, &kitchen);
        assert!(
            shown(&adapter),
            "a speaker refused in an earlier episode raises it again in a new one"
        );
    }

    // covers: S358
    #[test]
    fn a_new_sender_ends_the_ptp_port_episode() {
        use audiosync_airplay::error::{UnsupportedReason, Warning};

        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        let next = FakeAirPlay::new();
        let started = next.clone();
        adapter.audio.set_airplay_starter(Box::new(move || {
            Some(StartedSender::browsing(started.link(), None))
        }));
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.push(SenderEvent::Speaker {
            key: kitchen.key.clone(),
            event: audiosync_airplay::sender::SpeakerEvent::Warning(Warning::PtpUnavailable),
        });
        adapter.poll();
        fake.stop_running();
        adapter.poll();
        adapter.retry_airplay();
        assert!(
            !messages(&adapter).contains(&NoticeMessage::AirPlayPtpPortsTaken),
            "Retry starts a sender that binds PTP anew"
        );
        next.appear(&kitchen);
        adapter.poll();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        next.fail(&kitchen, ErrorKind::Unsupported(UnsupportedReason::Timing));
        adapter.poll();
        assert!(
            !messages(&adapter).contains(&NoticeMessage::AirPlayPtpPortsTaken),
            "a refusal the new sender reported no clash for names none"
        );
    }

    // covers: S358
    #[test]
    fn a_speaker_playing_with_no_row_off_for_ptp_clears_the_port_notice() {
        use audiosync_airplay::error::{UnsupportedReason, Warning};

        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        let den = device(3, "Den", OPEN_TXT);
        fake.appear(&den);
        adapter.poll();
        let shown = |adapter: &AudioAdapter<MockBackend>| {
            messages(adapter).contains(&NoticeMessage::AirPlayPtpPortsTaken)
        };
        let replay = |adapter: &mut AudioAdapter<MockBackend>| {
            fake.state(&kitchen, AirPlayState::Connecting);
            fake.state(&kitchen, AirPlayState::Playing);
            adapter.poll();
        };
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.push(SenderEvent::Speaker {
            key: kitchen.key.clone(),
            event: audiosync_airplay::sender::SpeakerEvent::Warning(Warning::PtpUnavailable),
        });
        adapter.set_speaker_enabled(&ap(&den), true);
        fake.fail(&den, ErrorKind::Unsupported(UnsupportedReason::Timing));
        adapter.poll();
        replay(&mut adapter);
        assert!(shown(&adapter), "Den is still off for PTP timing");
        adapter.set_speaker_enabled(&ap(&den), true);
        fake.state(&den, AirPlayState::Playing);
        adapter.poll();
        assert!(
            !shown(&adapter),
            "a speaker plays and no row is off for PTP"
        );

        fake.push(SenderEvent::Speaker {
            key: kitchen.key.clone(),
            event: audiosync_airplay::sender::SpeakerEvent::Warning(Warning::PtpUnavailable),
        });
        fake.fail(&den, ErrorKind::Unsupported(UnsupportedReason::Timing));
        adapter.poll();
        replay(&mut adapter);
        assert!(shown(&adapter), "Den is off for PTP timing again");
        adapter.set_speaker_enabled(&ap(&den), true);
        fake.fail(
            &den,
            ErrorKind::Unsupported(UnsupportedReason::PlaysThroughSpeakers),
        );
        adapter.poll();
        assert!(
            !shown(&adapter),
            "the last row off for PTP went off for another reason after a speaker played"
        );

        fake.push(SenderEvent::Speaker {
            key: kitchen.key.clone(),
            event: audiosync_airplay::sender::SpeakerEvent::Warning(Warning::PtpUnavailable),
        });
        adapter.set_speaker_enabled(&ap(&den), true);
        fake.fail(&den, ErrorKind::Unsupported(UnsupportedReason::Timing));
        adapter.poll();
        replay(&mut adapter);
        assert!(shown(&adapter), "Den is off for PTP timing once more");
        fake.gone(&den);
        adapter.poll();
        assert!(
            !shown(&adapter),
            "a row that left the list takes its reason"
        );
    }

    // covers: S222
    #[test]
    fn a_discovery_failure_leaves_a_notice() {
        let (mut adapter, fake, kitchen, study) = airplay_adapter();
        // The sender reports every receiver gone just before.
        fake.gone(&kitchen);
        fake.gone(&study);
        fake.push(SenderEvent::DiscoveryFailed);
        adapter.poll();
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::AirPlayStopped],
            "a speaker list that empties for good needs a hint"
        );
    }

    // covers: S101, S222
    #[test]
    fn retry_starts_a_new_sender_and_the_speakers_that_were_on_come_back() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        let next = FakeAirPlay::new();
        let started = next.clone();
        adapter.audio.set_airplay_starter(Box::new(move || {
            Some(StartedSender::browsing(started.link(), None))
        }));
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        adapter.set_speaker_volume(&ap(&kitchen), 30.0);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        fake.stop_running();
        adapter.poll();
        assert_eq!(messages(&adapter), [NoticeMessage::AirPlayStopped]);

        adapter.retry_airplay();
        assert!(messages(&adapter).is_empty(), "Retry clears the notice");
        assert!(adapter.snapshot().running, "streaming goes on");
        assert_eq!(
            next.take_calls(),
            [],
            "the capture feeds the new sender, which needs no restart (P143)"
        );
        next.appear(&kitchen);
        adapter.poll();
        let speaker = speaker_of(&adapter, &ap(&kitchen));
        assert!(speaker.enabled, "on again, as after a launch");
        assert_eq!(speaker.volume, 30.0);
        assert!(matches!(
            next.take_calls().as_slice(),
            [Call::Latency(8_820), Call::Add { id, .. }] if *id == id_of(&kitchen)
        ));
    }

    #[test]
    fn a_late_retry_leaves_a_working_sender_alone() {
        let (mut adapter, _fake, _, _) = airplay_adapter();
        let starts = std::sync::Arc::new(SyncCell::new(0));
        let counted = starts.clone();
        adapter.audio.set_airplay_starter(Box::new(move || {
            counted.set(counted.get() + 1);
            None
        }));
        adapter.retry_airplay();
        assert_eq!(
            starts.get(),
            0,
            "a Retry while the sender runs doesn't replace it"
        );
    }

    // covers: S222
    #[test]
    fn a_retry_whose_sender_cant_start_keeps_the_notice() {
        let (mut adapter, fake, _, _) = airplay_adapter();
        adapter.audio.set_airplay_starter(Box::new(|| None));
        fake.stop_running();
        adapter.poll();
        adapter.retry_airplay();
        assert_eq!(messages(&adapter), [NoticeMessage::AirPlayStopped]);
    }

    /// An adapter whose AirPlay sender comes from `senders` in turn: the
    /// first at launch, the others at each Retry.
    fn adapter_starting_airplay(senders: Vec<Option<StartedSender>>) -> AudioAdapter<MockBackend> {
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        let mut senders = senders.into_iter();
        audio.start_airplay(
            Box::new(move || senders.next().flatten()),
            PairingStore::in_memory(),
        );
        AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default())
    }

    // covers: S222
    #[test]
    fn a_sender_that_cant_start_at_launch_leaves_a_notice_whose_retry_starts_one() {
        let fake = FakeAirPlay::new();
        let mut adapter =
            adapter_starting_airplay(vec![None, Some(StartedSender::browsing(fake.link(), None))]);
        adapter.poll();
        assert_eq!(messages(&adapter), [NoticeMessage::AirPlayStopped]);

        adapter.retry_airplay();
        assert!(messages(&adapter).is_empty(), "Retry clears the notice");
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        fake.appear(&kitchen);
        adapter.poll();
        assert!(adapter.snapshot().speaker(&ap(&kitchen)).is_some());
    }

    /// The adapter at a launch with `kitchen` saved as on, whose AirPlay
    /// sender can't start then and comes from `fake` at the next start.
    fn launch_with_airplay_saved_on(
        name: &str,
        fake: &FakeAirPlay,
        kitchen: &Device,
    ) -> (AudioAdapter<MockBackend>, PathBuf) {
        let dir = test_dir(name);
        let path = dir.join(settings::FILE_NAME);
        let saved = Settings {
            airplay: BTreeMap::from([(
                id_of(kitchen),
                SavedSpeaker {
                    enabled: true,
                    ..SavedSpeaker::default()
                },
            )]),
            ..Settings::default()
        };
        std::fs::write(&path, saved.to_json()).expect("written");
        let mut audio = launch_audio();
        let mut senders = vec![None, Some(StartedSender::browsing(fake.link(), None))].into_iter();
        audio.start_airplay(
            Box::new(move || senders.next().flatten()),
            PairingStore::in_memory(),
        );
        (launch(audio, &path), dir)
    }

    // covers: S101
    #[test]
    fn airplay_speakers_saved_as_on_come_on_once_retry_starts_the_sender() {
        let fake = FakeAirPlay::new();
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let (mut adapter, dir) =
            launch_with_airplay_saved_on("adapter-airplay-saved-on-retry", &fake, &kitchen);
        adapter.poll();
        adapter.retry_airplay();
        fake.appear(&kitchen);
        adapter.poll();
        assert!(speaker_of(&adapter, &ap(&kitchen)).enabled, "on, as saved");
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S290, S515
    #[test]
    fn an_airplay_speaker_comes_on_at_its_saved_volume_once_retry_starts_the_sender() {
        let fake = FakeAirPlay::new();
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let mut adapter =
            adapter_starting_airplay(vec![None, Some(StartedSender::browsing(fake.link(), None))]);
        adapter.restore(Settings {
            airplay: BTreeMap::from([(
                id_of(&kitchen),
                SavedSpeaker {
                    enabled: true,
                    volume: 25.0,
                    ..SavedSpeaker::default()
                },
            )]),
            ..Settings::default()
        });
        adapter.poll();
        adapter.retry_airplay();
        fake.appear(&kitchen);
        adapter.poll();
        let row = speaker_of(&adapter, &ap(&kitchen));
        assert!(row.enabled, "on, as saved");
        assert_eq!(row.own_volume, Some(25.0));
    }

    // covers: S290, S518
    #[test]
    fn a_speaker_out_of_its_zone_before_the_sender_starts_comes_on_as_it_was_heard() {
        let fake = FakeAirPlay::new();
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let mut adapter =
            adapter_starting_airplay(vec![None, Some(StartedSender::browsing(fake.link(), None))]);
        adapter.restore(Settings {
            speaker_zones: vec![SavedZone {
                volume: 10.0,
                ..zone(vec![ap(&kitchen)])
            }],
            airplay: BTreeMap::from([(
                id_of(&kitchen),
                SavedSpeaker {
                    enabled: true,
                    volume: 500.0,
                    ..SavedSpeaker::default()
                },
            )]),
            ..Settings::default()
        });
        adapter.poll();
        adapter.remove_from_zone(&ap(&kitchen));
        adapter.retry_airplay();
        fake.appear(&kitchen);
        adapter.poll();
        let row = speaker_of(&adapter, &ap(&kitchen));
        assert_eq!(row.own_volume, Some(50.0), "10 % of 500");
    }

    // covers: S101
    #[test]
    fn a_sender_restarted_after_a_failed_launch_start_clears_the_notice_and_saved_speakers_come_on()
    {
        let fake = FakeAirPlay::new();
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let (mut adapter, dir) =
            launch_with_airplay_saved_on("adapter-airplay-saved-on-restart", &fake, &kitchen);
        adapter.poll();
        assert_eq!(messages(&adapter), [NoticeMessage::AirPlayStopped]);
        let ten_seconds = std::time::Duration::from_secs(10).as_millis()
            / crate::audio::outputs::POLL_PERIOD.as_millis();
        for _ in 0..ten_seconds {
            adapter.poll();
        }
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        fake.appear(&kitchen);
        adapter.poll();
        assert!(speaker_of(&adapter, &ap(&kitchen)).enabled, "on, as saved");
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S101
    #[test]
    fn an_airplay_speaker_saved_as_on_stays_off_after_a_preset_without_it_until_the_sender_runs() {
        let fake = FakeAirPlay::new();
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let (mut adapter, dir) =
            launch_with_airplay_saved_on("adapter-airplay-saved-on-preset", &fake, &kitchen);
        adapter.poll();
        turn_on(&mut adapter, HEADPHONES);
        adapter.save_preset("Evening").expect("saved");
        adapter.recall_preset("preset:1");
        adapter.retry_airplay();
        fake.appear(&kitchen);
        adapter.poll();
        assert!(
            !speaker_of(&adapter, &ap(&kitchen)).enabled,
            "the preset left it off"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S101
    #[test]
    fn an_airplay_speaker_saved_as_on_stays_off_after_its_zone_goes_off_until_the_sender_runs() {
        let fake = FakeAirPlay::new();
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let (mut adapter, dir) =
            launch_with_airplay_saved_on("adapter-airplay-saved-on-zone", &fake, &kitchen);
        adapter.poll();
        turn_on(&mut adapter, HEADPHONES);
        adapter.set_running(true);
        adapter.add_zone("Upstairs", &[key(HEADPHONES), ap(&kitchen)]);
        adapter.toggle_zone("zone:1");
        assert!(!enabled(&adapter, HEADPHONES), "the zone went off");
        adapter.retry_airplay();
        fake.appear(&kitchen);
        adapter.poll();
        assert!(
            !speaker_of(&adapter, &ap(&kitchen)).enabled,
            "its zone left it off"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S101
    #[test]
    fn an_airplay_speaker_saved_as_on_and_hidden_before_the_sender_runs_stays_off_once_shown() {
        let fake = FakeAirPlay::new();
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let (mut adapter, dir) =
            launch_with_airplay_saved_on("adapter-airplay-saved-on-hidden", &fake, &kitchen);
        adapter.poll();
        // Hidden as the Hidden Speakers list holds it; it has no row to hide yet.
        adapter.hidden.push(SavedHidden {
            key: ap(&kitchen),
            name: "Kitchen".to_owned(),
            kind: "AirPlay".to_owned(),
        });
        adapter.retry_airplay();
        fake.appear(&kitchen);
        adapter.poll();
        adapter.unhide_speaker(&ap(&kitchen));
        fake.appear(&device(2, "Den", OPEN_TXT));
        adapter.poll();
        assert!(
            !speaker_of(&adapter, &ap(&kitchen)).enabled,
            "hiding it switched it off"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S222
    #[test]
    fn a_discovery_that_cant_start_at_launch_leaves_a_notice_whose_retry_starts_a_sender() {
        let first = FakeAirPlay::new();
        let second = FakeAirPlay::new();
        let mut adapter = adapter_starting_airplay(vec![
            Some(StartedSender {
                link: first.link(),
                feed: None,
                browsing: false,
            }),
            Some(StartedSender::browsing(second.link(), None)),
        ]);
        adapter.poll();
        assert_eq!(messages(&adapter), [NoticeMessage::AirPlayStopped]);

        adapter.retry_airplay();
        assert!(messages(&adapter).is_empty());
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        second.appear(&kitchen);
        adapter.poll();
        assert!(adapter.snapshot().speaker(&ap(&kitchen)).is_some());
    }

    /// Twenty seconds of polls: the UI polls twice a second.
    const POLLS_IN_20_S: u32 = 40;

    fn poll_times(adapter: &mut AudioAdapter<MockBackend>, polls: u32) {
        for _ in 0..polls {
            adapter.poll();
        }
    }

    /// Whether the speaker list says that no AirPlay speaker was found.
    fn none_found_hint(adapter: &AudioAdapter<MockBackend>) -> bool {
        adapter.snapshot().airplay_none_found
    }

    /// A sender that browses but finds nothing (a firewall that blocks
    /// discovery, a Public network) must not leave an empty list without a
    /// hint; it is a note in the list, not a notice.
    // covers: S396 (the hint after 20 s of an empty list)
    #[test]
    fn twenty_seconds_of_discovery_without_an_airplay_speaker_show_a_hint() {
        let fake = FakeAirPlay::new();
        let mut adapter =
            adapter_starting_airplay(vec![Some(StartedSender::browsing(fake.link(), None))]);
        assert!(!none_found_hint(&adapter), "not at launch");
        poll_times(&mut adapter, POLLS_IN_20_S - 1);
        assert!(!none_found_hint(&adapter), "not before 20 seconds");
        assert!(adapter.poll(), "the snapshot changes as the hint shows");
        assert!(
            none_found_hint(&adapter),
            "an empty AirPlay list after 20 seconds needs a hint"
        );
        assert!(messages(&adapter).is_empty(), "a note, not a notice");
    }

    #[test]
    fn the_none_found_log_line_names_windows_firewall_only_on_windows() {
        let fake = FakeAirPlay::new();
        let mut adapter =
            adapter_starting_airplay(vec![Some(StartedSender::browsing(fake.link(), None))]);
        let dir = test_dir("adapter-none-found-log");
        adapter.log = DebugLog::new(Some(dir.join(FILE_NAME)));
        poll_times(&mut adapter, POLLS_IN_20_S);
        assert!(adapter.log.flush(TEST_FLUSH));
        let messages = read_messages(&dir.join(FILE_NAME));
        let line = messages
            .iter()
            .find(|m| m.contains("found no receiver"))
            .expect("the note is logged");
        assert_eq!(line.contains("Windows Firewall"), cfg!(windows), "{line}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The flyout's empty list says it is looking until the none-found note
    /// takes over, and stops once a speaker is listed.
    // covers: S393
    #[test]
    fn discovery_without_a_speaker_is_searching_until_the_none_found_hint() {
        let fake = FakeAirPlay::new();
        let mut adapter =
            adapter_starting_airplay(vec![Some(StartedSender::browsing(fake.link(), None))]);
        assert!(adapter.poll(), "the snapshot changes as the search shows");
        assert!(adapter.snapshot().airplay_searching, "right after launch");
        poll_times(&mut adapter, POLLS_IN_20_S - 1);
        let snapshot = adapter.snapshot();
        assert!(
            !snapshot.airplay_searching,
            "the none-found hint replaces it"
        );
        assert!(snapshot.airplay_none_found);

        let fake = FakeAirPlay::new();
        let mut adapter =
            adapter_starting_airplay(vec![Some(StartedSender::browsing(fake.link(), None))]);
        poll_times(&mut adapter, 2);
        fake.appear(&device(2, "Study", PASSWORD_TXT));
        adapter.poll();
        assert!(!adapter.snapshot().airplay_searching, "a speaker was found");
    }

    // covers: S396 (the hint after 20 s of an empty list)
    #[test]
    fn the_none_found_hint_goes_once_a_speaker_appears_and_comes_back_20_seconds_after_all_are_gone()
     {
        let fake = FakeAirPlay::new();
        let mut adapter =
            adapter_starting_airplay(vec![Some(StartedSender::browsing(fake.link(), None))]);
        poll_times(&mut adapter, POLLS_IN_20_S);
        assert!(none_found_hint(&adapter));

        // Any receiver shows that discovery works, even one AudioSync can't
        // play yet.
        let study = device(2, "Study", PASSWORD_TXT);
        fake.appear(&study);
        assert!(adapter.poll(), "the snapshot changes as the hint goes");
        assert!(!none_found_hint(&adapter), "a speaker was found");
        poll_times(&mut adapter, 3 * POLLS_IN_20_S);
        assert!(
            !none_found_hint(&adapter),
            "it stays away while one is listed"
        );

        fake.gone(&study);
        poll_times(&mut adapter, POLLS_IN_20_S - 1);
        assert!(
            !none_found_hint(&adapter),
            "not before another 20 seconds without one"
        );
        adapter.poll();
        assert!(
            none_found_hint(&adapter),
            "back after 20 seconds without one"
        );
    }

    // covers: S396 (the hint after 20 s of an empty list)
    #[test]
    fn a_speaker_found_within_20_seconds_keeps_the_none_found_hint_away() {
        let fake = FakeAirPlay::new();
        let mut adapter =
            adapter_starting_airplay(vec![Some(StartedSender::browsing(fake.link(), None))]);
        poll_times(&mut adapter, POLLS_IN_20_S - 5);
        fake.appear(&device(1, "Kitchen", OPEN_TXT));
        poll_times(&mut adapter, 3 * POLLS_IN_20_S);
        assert!(!none_found_hint(&adapter));
    }

    /// While discovery is dead, the AirPlay notice and its Retry say so: the
    /// list never adds the hint, even once that notice is dismissed.
    // covers: S396 (no hint while the sender is not up)
    #[test]
    fn no_none_found_hint_while_discovery_is_dead() {
        // Without AirPlay at all.
        let mut without_airplay = adapter();
        poll_times(&mut without_airplay, 3 * POLLS_IN_20_S);
        assert!(!none_found_hint(&without_airplay), "no AirPlay");

        // Discovery couldn't start.
        let fake = FakeAirPlay::new();
        let mut adapter = adapter_starting_airplay(vec![Some(StartedSender {
            link: fake.link(),
            feed: None,
            browsing: false,
        })]);
        poll_times(&mut adapter, 3 * POLLS_IN_20_S);
        assert!(!none_found_hint(&adapter), "discovery couldn't start");
        adapter.dismiss_all_notices();
        poll_times(&mut adapter, 3 * POLLS_IN_20_S);
        assert!(
            !none_found_hint(&adapter),
            "discovery couldn't start, notice dismissed"
        );

        // No sender at all.
        let mut adapter = adapter_starting_airplay(vec![None]);
        poll_times(&mut adapter, 3 * POLLS_IN_20_S);
        assert!(!none_found_hint(&adapter), "no sender");

        // A sender that stopped after an internal error.
        let fake = FakeAirPlay::new();
        let mut adapter =
            adapter_starting_airplay(vec![Some(StartedSender::browsing(fake.link(), None))]);
        fake.stop_running();
        poll_times(&mut adapter, 3 * POLLS_IN_20_S);
        assert!(!none_found_hint(&adapter), "the sender stopped");
    }

    /// No 10 s timer restarts a sender that stopped by itself: once its
    /// notice is dismissed, Refresh Devices (F5) is the way back to AirPlay.
    // covers: S396
    #[test]
    fn refresh_devices_starts_a_stopped_airplay_sender_again_once_its_notice_is_dismissed() {
        let (mut adapter, fake, _, _) = airplay_adapter();
        let next = FakeAirPlay::new();
        let started = next.clone();
        let refreshes = std::sync::Arc::new(SyncCell::new(0));
        let counted = refreshes.clone();
        adapter.audio.set_airplay_starter(Box::new(move || {
            counted.set(counted.get() + 1);
            (counted.get() > 1).then(|| StartedSender::browsing(started.link(), None))
        }));
        fake.stop_running();
        adapter.poll();
        adapter.dismiss_all_notices();
        adapter.refresh_devices();
        assert_eq!(refreshes.get(), 1);
        assert!(
            messages(&adapter).is_empty(),
            "a refresh whose sender can't start leaves the notice dismissed"
        );
        adapter.refresh_devices();
        let den = device(3, "Den", OPEN_TXT);
        next.appear(&den);
        adapter.poll();
        assert!(adapter.snapshot().speaker(&ap(&den)).is_some());
    }

    // covers: S396
    #[test]
    fn refresh_devices_leaves_a_running_airplay_sender_alone() {
        let (mut adapter, _fake, _, _) = airplay_adapter();
        let starts = std::sync::Arc::new(SyncCell::new(0));
        let counted = starts.clone();
        adapter.audio.set_airplay_starter(Box::new(move || {
            counted.set(counted.get() + 1);
            None
        }));
        adapter.refresh_devices();
        assert_eq!(starts.get(), 0);
    }

    /// After a Wi-Fi switch only a fresh browse finds the speakers there.
    // covers: S352
    #[test]
    fn refresh_devices_browses_afresh_and_counts_the_none_found_20_s_again() {
        let mut audio = MockBackend::empty();
        let airplay = FakeAirPlay::new();
        audio.set_airplay(airplay.link(), None);
        let cast = FakeCast::default();
        audio.set_cast(cast.link());
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        poll_times(&mut adapter, POLLS_IN_20_S);
        assert!(none_found_hint(&adapter));
        airplay.take_calls();
        adapter.refresh_devices();
        assert_eq!(airplay.take_calls(), [Call::BrowseAgain]);
        assert_eq!(cast.state().browses_again, 1);
        assert!(!none_found_hint(&adapter));
        poll_times(&mut adapter, POLLS_IN_20_S - 1);
        assert!(!none_found_hint(&adapter), "not before 20 seconds");
        adapter.poll();
        assert!(none_found_hint(&adapter));
    }

    // covers: S396, S222
    #[test]
    fn the_none_found_hint_goes_when_discovery_stops_and_counts_again_after_retry() {
        let first = FakeAirPlay::new();
        let second = FakeAirPlay::new();
        let mut adapter = adapter_starting_airplay(vec![
            Some(StartedSender::browsing(first.link(), None)),
            Some(StartedSender::browsing(second.link(), None)),
        ]);
        poll_times(&mut adapter, POLLS_IN_20_S);
        assert!(none_found_hint(&adapter));

        first.push(SenderEvent::DiscoveryFailed);
        assert!(adapter.poll());
        assert!(
            !none_found_hint(&adapter),
            "the AirPlay notice and its Retry take over"
        );
        assert_eq!(messages(&adapter), [NoticeMessage::AirPlayStopped]);
        poll_times(&mut adapter, 3 * POLLS_IN_20_S);
        assert!(!none_found_hint(&adapter));

        adapter.retry_airplay();
        poll_times(&mut adapter, POLLS_IN_20_S - 1);
        assert!(
            !none_found_hint(&adapter),
            "the new sender gets its own 20 seconds"
        );
        adapter.poll();
        assert!(none_found_hint(&adapter));
    }

    // covers: S141
    #[test]
    fn a_source_switch_keeps_airplay_speakers_in_the_stream() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        assert!(adapter.snapshot().running);
        fake.take_calls();
        adapter.select_source(&player());
        assert_eq!(
            captures(&adapter)[1],
            (LoopbackMode::IncludeTree, PLAYER_PID),
            "capture starts again from the player"
        );
        assert_eq!(
            fake.take_calls(),
            [],
            "the speaker stays in the stream and its timeline goes on (S141)"
        );
        assert!(adapter.snapshot().running);
    }

    fn switch_failed(new: SwitchName, old: SwitchName) -> NoticeMessage {
        NoticeMessage::SwitchFailed { new, old }
    }

    fn player_name() -> SwitchName {
        SwitchName::Source(SourceName::Named("Player".into()))
    }

    // covers: S141
    #[test]
    fn a_source_that_cant_start_gives_way_to_the_old_one_under_the_same_airplay_speaker() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.take_calls();
        adapter.audio.refuse_next_capture(BackendError::DeviceGone);
        adapter.select_source(&player());
        let state = adapter.snapshot();
        assert!(state.running, "streaming goes on");
        assert_eq!(state.source_id, "system", "the old source is stored again");
        assert_eq!(adapter.audio.running_source(), Some(SourceId::WholeSystem));
        assert_eq!(
            fake.take_calls(),
            [],
            "the speaker stays in the stream and its timeline goes on"
        );
        assert_eq!(
            messages(&adapter),
            [switch_failed(player_name(), SwitchName::System)]
        );

        // Picking the source that plays clears the notice too.
        adapter.select_source("system");
        assert!(messages(&adapter).is_empty());
        adapter.audio.refuse_next_capture(BackendError::DeviceGone);
        adapter.select_source(&player());
        assert_eq!(messages(&adapter).len(), 1);

        // Another pick clears the notice, and this time the player starts.
        adapter.select_source(&player());
        assert!(messages(&adapter).is_empty());
        assert_eq!(
            adapter.audio.running_source(),
            Some(SourceId::App {
                root_pid: PLAYER_PID
            })
        );

        // Only when the old source can't start again either does streaming
        // stop, with the new choice stored and the start notice.
        adapter
            .audio
            .refuse_captures(Some(BackendError::DeviceGone));
        adapter.select_source("system");
        let state = adapter.snapshot();
        assert!(!state.running);
        assert_eq!(state.source_id, "system");
        assert_eq!(messages(&adapter), [NoticeMessage::CaptureFailed]);
    }

    // covers: S141
    #[test]
    fn the_switch_notice_goes_when_the_last_airplay_speaker_drops() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        adapter.audio.refuse_next_capture(BackendError::DeviceGone);
        adapter.select_source(&player());
        assert_eq!(
            messages(&adapter),
            [switch_failed(player_name(), SwitchName::System)]
        );

        fake.fail(&kitchen, ErrorKind::PairingRequired);
        adapter.poll();
        assert!(!adapter.snapshot().running);
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::AirPlayCantPlay {
                speaker: "Kitchen".to_owned(),
                problem: ui_model::AirPlayProblem::NotAccepted,
            }]
        );
    }

    // covers: S141
    #[test]
    fn the_switch_notice_goes_when_the_last_local_output_fails_to_start() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.audio.refuse_next_capture(BackendError::DeviceGone);
        adapter.select_source(&player());
        assert_eq!(
            messages(&adapter),
            [switch_failed(player_name(), SwitchName::System)]
        );

        adapter.audio_mut().end_renderer(SPEAKERS);
        adapter
            .audio_mut()
            .fail_output(SPEAKERS, Some(BackendError::UnsupportedFormat));
        adapter.poll();
        assert!(!adapter.snapshot().running);
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::SpeakerFailed {
                speaker: "Speakers".into()
            }]
        );
    }

    // covers: S141
    #[test]
    fn a_source_that_fails_once_the_old_outputs_faded_gives_way_under_the_same_cast_speaker() {
        let (mut adapter, fake) = cast_adapter();
        adapter.audio.add_app(PLAYER_PID, "player.exe");
        adapter.refresh_sources();
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        assert!(adapter.snapshot().running);
        assert_eq!(fake.state().started, [cast_device(CAST_KITCHEN)]);

        adapter.audio.driver().hold_fades(true);
        adapter.audio.refuse_next_capture(BackendError::DeviceGone);
        adapter.select_source(&player());
        adapter.audio.driver().hold_fades(false);
        adapter.poll();
        let state = adapter.snapshot();
        assert!(state.running, "streaming goes on");
        assert_eq!(state.source_id, "system", "the old source is stored again");
        assert_eq!(fake.state().stops, 0, "the Cast session goes on");
        assert_eq!(fake.state().started.len(), 1, "and isn't started again");
        assert_eq!(
            playing(&adapter),
            [SPEAKERS],
            "the local output plays again"
        );
        assert_eq!(
            messages(&adapter),
            [switch_failed(player_name(), SwitchName::System)]
        );

        // The user's stop clears the notice.
        adapter.set_running(false);
        assert!(messages(&adapter).is_empty());
    }

    // covers: S141
    #[test]
    fn an_input_or_channel_pair_that_cant_start_gives_way_to_the_old_one() {
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Interface (USB Audio)", "USB");
        adapter.audio.set_input_channels(MIC, 6);
        adapter.refresh_sources();
        turn_on(&mut adapter, SPEAKERS);
        assert!(adapter.snapshot().running);

        // A microphone Windows blocks: the old source plays on, and the
        // notice says where to allow it.
        adapter
            .audio
            .refuse_next_capture(BackendError::MicrophoneBlocked);
        adapter.select_source(&mic());
        let state = adapter.snapshot();
        assert!(state.running);
        assert_eq!(state.source_id, "system");
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::MicrophoneBlocked {
                source: "Interface (USB Audio)".to_owned()
            }]
        );

        adapter.select_source(&mic());
        assert!(messages(&adapter).is_empty());
        assert_eq!(input_pair_captures(&adapter), [(MIC.to_owned(), 0)]);

        // Channels 3-4 can't start: 1-2 play on and stay stored.
        adapter.audio.refuse_next_capture(BackendError::DeviceGone);
        adapter.select_input_pair(1);
        let state = adapter.snapshot();
        assert!(state.running);
        assert_eq!(state.source_id, mic());
        assert_eq!(state.input_pair, 0, "the old pair is stored again");
        assert!(adapter.current_settings().input_pairs.is_empty());
        assert_eq!(
            input_pair_captures(&adapter),
            [(MIC.to_owned(), 0), (MIC.to_owned(), 0)]
        );
        assert_eq!(
            messages(&adapter),
            [switch_failed(
                SwitchName::Channels { first: 3, last: 4 },
                SwitchName::Channels { first: 1, last: 2 }
            )]
        );

        // Picking the pair that plays clears the notice.
        adapter.select_input_pair(0);
        assert!(messages(&adapter).is_empty());
        adapter.audio.refuse_next_capture(BackendError::DeviceGone);
        adapter.select_input_pair(1);
        assert_eq!(messages(&adapter).len(), 1);

        // Picking the pair again tries it again and clears the notice.
        adapter.select_input_pair(1);
        assert!(messages(&adapter).is_empty());
        assert_eq!(
            input_pair_captures(&adapter).last(),
            Some(&(MIC.to_owned(), 1))
        );
    }

    // covers: S163
    #[test]
    fn picking_the_whole_system_again_after_the_app_quit_clears_the_switch_notice() {
        let mut adapter = adapter();
        adapter.set_when_source_quits(WhenSourceQuits::SwitchToSystem);
        adapter.select_source(&player());
        turn_on(&mut adapter, SPEAKERS);
        adapter.audio_mut().quit_app(PLAYER_PID);
        adapter.poll();
        adapter.poll();
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::SourceSwitched {
                source: SourceName::Named("Player".into()),
                started: true,
            }]
        );

        adapter.select_source("system");
        assert!(messages(&adapter).is_empty());
        assert!(adapter.snapshot().running, "streaming goes on");
        assert_eq!(captures(&adapter).len(), 2, "with no capture restart");
    }

    // covers: S163
    #[test]
    fn another_source_clears_the_notice_that_the_old_one_isnt_connected() {
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Microphone (USB Audio)", "USB");
        adapter.refresh_sources();
        adapter.select_source(&mic());
        adapter.audio.disconnect_input(MIC);
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_running(true);
        assert!(!adapter.snapshot().running);
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::InputNotConnected {
                source: "Microphone (USB Audio)".to_owned()
            }]
        );
        adapter.select_source("system");
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S163
    #[test]
    fn another_source_keeps_the_notice_that_no_speaker_is_on() {
        let mut adapter = adapter();
        assert!(!adapter.start_session(StartOrigin::AutoConnect));
        assert_eq!(messages(&adapter), [NoticeMessage::NoSpeaker]);
        adapter.select_source(&player());
        assert_eq!(messages(&adapter), [NoticeMessage::NoSpeaker]);
    }

    // covers: S344
    #[test]
    fn a_phone_pick_of_the_source_still_playing_clears_the_failed_switch_notice() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.audio.refuse_next_capture(BackendError::DeviceGone);
        adapter.select_source(&player());
        assert_eq!(
            messages(&adapter),
            [switch_failed(player_name(), SwitchName::System)]
        );
        let started = captures(&adapter).len();

        let again = audiosync_remote::Command::Source {
            id: "system".to_owned(),
        };
        let actions = crate::remote::actions(&again, &adapter.snapshot(), |_| true);
        for action in actions.expect("listed") {
            if let crate::remote::Action::Source { id } = action {
                adapter.select_source(&id);
            }
        }
        assert!(messages(&adapter).is_empty());
        assert!(adapter.snapshot().running, "streaming goes on");
        assert_eq!(captures(&adapter).len(), started, "with no capture restart");
    }

    // covers: S344, S355
    #[test]
    fn the_phone_gets_an_unplugged_chosen_input_greyed_under_its_plain_name() {
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Microphone (USB Audio)", "USB");
        adapter.refresh_sources();
        adapter.select_source(&mic());
        adapter.audio.disconnect_input(MIC);
        adapter.refresh_sources();
        let page = crate::remote::snapshot(
            &adapter.snapshot(),
            |_| true,
            None,
            "Studio PC",
            &crate::remote::tests::Text,
        );
        let (input, rest) = page.sources.split_last().expect("listed");
        assert_eq!(input.name, "Microphone (USB Audio)");
        assert!(!input.available, "the page can't pick it");
        assert_eq!(input.notice.as_deref(), Some("not connected"));
        assert!(
            rest.iter()
                .all(|source| source.available && source.notice.is_none())
        );
    }

    fn page(adapter: &AudioAdapter<MockBackend>) -> audiosync_remote::State {
        crate::remote::snapshot(
            &adapter.snapshot(),
            |_| true,
            None,
            "Studio PC",
            &crate::remote::tests::Text,
        )
    }

    fn phone_pick(adapter: &AudioAdapter<MockBackend>, id: &str) -> Vec<crate::remote::Action> {
        let pick = audiosync_remote::Command::Source { id: id.to_owned() };
        crate::remote::actions(&pick, &adapter.snapshot(), |_| true).expect("listed")
    }

    // covers: S353
    #[test]
    fn the_phone_gets_an_app_by_its_executable_the_same_after_it_starts_again() {
        let mut adapter = adapter();
        adapter.select_source(&player());
        let before = page(&adapter);
        assert_eq!(before.source_id.as_deref(), Some("app:player.exe"));
        assert!(
            before
                .sources
                .iter()
                .all(|source| !source.id.contains("2000")),
            "no process ID: {:?}",
            before.sources
        );
        adapter.audio_mut().quit_app(PLAYER_PID);
        adapter.audio_mut().add_app(2100, "player.exe");
        adapter.refresh_sources();
        assert_eq!(page(&adapter).source_id, before.source_id);
        assert_eq!(
            phone_pick(&adapter, "app:player.exe"),
            [crate::remote::Action::Source {
                id: "app:2100:player.exe".to_owned()
            }]
        );
    }

    // covers: S353
    #[test]
    fn two_processes_of_one_app_are_one_page_entry_that_picks_the_one_in_use() {
        let mut adapter = adapter();
        adapter.audio_mut().add_app(2100, "player.exe");
        adapter.refresh_sources();
        let picker: Vec<String> = adapter
            .snapshot()
            .sources
            .iter()
            .map(|s| s.id.clone())
            .collect();
        assert_eq!(picker.len(), 3, "the window lists both: {picker:?}");
        let ids: Vec<String> = page(&adapter).sources.into_iter().map(|s| s.id).collect();
        assert_eq!(ids, ["system", "app:player.exe"]);
        let first = crate::remote::Action::Source {
            id: picker[1].clone(),
        };
        assert_eq!(phone_pick(&adapter, "app:player.exe"), [first]);
        adapter.select_source(&picker[2]);
        assert_eq!(page(&adapter).source_id.as_deref(), Some("app:player.exe"));
        let in_use = crate::remote::Action::Source {
            id: picker[2].clone(),
        };
        assert_eq!(phone_pick(&adapter, "app:player.exe"), [in_use]);
    }

    // covers: S353
    #[test]
    fn the_phone_gets_the_several_apps_list_with_an_app_only_a_mix_holds_as_not_running() {
        let mut adapter = adapter();
        adapter.audio.add_app(3000, "browser.exe");
        adapter.refresh_sources();
        adapter.toggle_mix_app("player.exe");
        adapter.toggle_mix_app("browser.exe");
        adapter.audio_mut().quit_app(3000);
        adapter.refresh_sources();
        let window = adapter.snapshot().mix_apps;
        assert_eq!(window.len(), 2, "{window:?}");
        let expected: Vec<serde_json::Value> = window
            .iter()
            .map(|app| {
                let running = app.id != "browser.exe";
                serde_json::json!({"id": app.id, "name": app.name, "running": running})
            })
            .collect();
        let phone: serde_json::Value = serde_json::from_str(&page(&adapter).to_json(1)).unwrap();
        assert_eq!(phone["mix_apps"], serde_json::Value::Array(expected));
    }

    // covers: S211 (the several-apps list sorts an app that isn't running by name)
    #[test]
    fn the_several_apps_list_sorts_an_app_that_is_not_running_among_the_others() {
        let mut adapter = adapter();
        adapter.audio_mut().add_app(3000, "alpha.exe");
        adapter.audio_mut().add_app(4000, "zebra.exe");
        adapter.refresh_sources();
        adapter.toggle_mix_app("alpha.exe");
        adapter.audio_mut().quit_app(3000);
        adapter.refresh_sources();
        let names: Vec<String> = adapter
            .snapshot()
            .mix_apps
            .into_iter()
            .map(|app| app.name)
            .collect();
        assert_eq!(names, ["Alpha", "Player", "Zebra"]);
    }

    // covers: S211 (an accented name sorts with its base letter, as on the Mac)
    #[test]
    fn the_several_apps_list_sorts_an_accented_name_with_its_base_letter() {
        let mut adapter = adapter();
        adapter.audio_mut().add_app(3000, "éclair.exe");
        adapter.audio_mut().add_app(4000, "zebra.exe");
        // "Café.exe" sorts before "cafe.exe" by ID, so only the name's accent puts it after.
        adapter.audio_mut().add_app(5000, "Café.exe");
        adapter.audio_mut().add_app(6000, "cafe.exe");
        adapter.refresh_sources();
        let ids: Vec<String> = adapter
            .snapshot()
            .mix_apps
            .into_iter()
            .map(|app| app.id)
            .collect();
        assert_eq!(
            ids,
            [
                "cafe.exe",
                "Café.exe",
                "éclair.exe",
                "player.exe",
                "zebra.exe"
            ]
        );
    }

    // covers: S353, S354
    #[test]
    fn the_phone_gets_an_app_only_the_last_mix_holds_once_as_not_running() {
        let mut adapter = adapter();
        adapter.audio.add_app(3000, "browser.exe");
        adapter.refresh_sources();
        adapter.toggle_mix_app("player.exe");
        adapter.toggle_mix_app("browser.exe");
        adapter.select_source(SYSTEM_KEY);
        adapter.audio_mut().quit_app(3000);
        adapter.refresh_sources();
        let phone: serde_json::Value = serde_json::from_str(&page(&adapter).to_json(1)).unwrap();
        let running = |id: &str| -> Vec<bool> {
            phone["mix_apps"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|app| app["id"] == id)
                .map(|app| app["running"].as_bool().unwrap())
                .collect()
        };
        assert_eq!(running("player.exe"), [true], "{}", phone["mix_apps"]);
        assert_eq!(running("browser.exe"), [false], "{}", phone["mix_apps"]);
    }

    fn phone_mix(adapter: &mut AudioAdapter<MockBackend>, apps: &[&str]) {
        let mix = audiosync_remote::Command::Mix {
            apps: apps.iter().map(|app| (*app).to_owned()).collect(),
        };
        let actions = crate::remote::actions(&mix, &adapter.snapshot(), |_| true);
        for action in actions.expect("taken") {
            if let crate::remote::Action::Mix { apps } = action {
                adapter.select_mix(&apps);
            }
        }
    }

    // covers: S353
    #[test]
    fn a_phone_mix_selects_the_apps_as_the_several_apps_list_would() {
        let mut adapter = adapter();
        adapter.audio.add_app(3000, "browser.exe");
        adapter.audio.add_app(4000, "chat.exe");
        adapter.refresh_sources();
        turn_on(&mut adapter, SPEAKERS);
        let before = captures(&adapter).len();
        phone_mix(&mut adapter, &["browser.exe", "player.exe"]);
        let mix = "mix:only:browser.exe,player.exe";
        assert_eq!(adapter.snapshot().source_id, mix);
        let started = captures(&adapter).len();
        assert!(started > before, "selected as a pick in the picker");

        for (apps, why) in [
            (&["player.exe", "browser.exe"][..], "the mix in use"),
            (&["gone.exe"][..], "no app still listed"),
        ] {
            phone_mix(&mut adapter, apps);
            assert_eq!(adapter.snapshot().source_id, mix, "{why}");
            assert_eq!(captures(&adapter).len(), started, "{why}: no restart");
        }

        phone_mix(&mut adapter, &["chat.exe"]);
        assert_eq!(page(&adapter).source_id.as_deref(), Some("app:chat.exe"));
        let started = captures(&adapter).len();
        phone_mix(&mut adapter, &["chat.exe"]);
        assert_eq!(
            captures(&adapter).len(),
            started,
            "the app in use: no restart"
        );
    }

    // covers: S163
    #[test]
    fn another_channel_pair_while_stopped_clears_the_notice_of_why_the_input_stopped() {
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Interface (USB Audio)", "USB");
        adapter.audio.set_input_channels(MIC, 4);
        adapter.refresh_sources();
        turn_on(&mut adapter, SPEAKERS);
        adapter.select_source(&mic());
        // Still listed, so the lost capture takes its tries and stops (S329).
        adapter.audio.refuse_captures(Some(BackendError::InputGone));
        adapter.audio.fail_capture(BackendError::InputGone);
        for _ in 0..20 {
            adapter.poll();
        }
        let unplugged = NoticeMessage::InputDisconnected {
            source: "Interface (USB Audio)".to_owned(),
        };
        assert_eq!(messages(&adapter), std::slice::from_ref(&unplugged));

        adapter.select_input_pair(0);
        assert_eq!(
            messages(&adapter),
            [unplugged],
            "the pair already chosen keeps the notice of why streaming stopped"
        );

        adapter.select_input_pair(1);
        assert!(messages(&adapter).is_empty());
        assert!(!adapter.snapshot().running, "streaming stays stopped");
    }

    // covers: S163
    #[test]
    fn picking_the_playing_input_again_keeps_the_busy_input_notice() {
        let mut adapter = adapter();
        adapter
            .audio
            .connect_input(MIC, "Interface (USB Audio)", "USB");
        adapter.refresh_sources();
        turn_on(&mut adapter, SPEAKERS);
        adapter.select_source(&mic());
        adapter.audio.fail_capture(BackendError::DeviceGone);
        adapter
            .audio
            .refuse_captures(Some(BackendError::DeviceBusy));
        for _ in 0..20 {
            adapter.poll();
        }
        assert!(adapter.snapshot().running, "the outputs play on");
        assert_eq!(messages(&adapter), [NoticeMessage::CaptureFailed]);

        adapter.select_source(&mic());
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::CaptureFailed],
            "another app still holds the input (S333)"
        );
        assert!(adapter.snapshot().running);
    }

    // covers: S163
    #[test]
    fn picking_the_stopped_source_again_keeps_the_notice_that_its_app_quit() {
        let mut adapter = adapter();
        // Linux's Stop, which Windows no longer has (S142).
        adapter.set_when_source_quits(WhenSourceQuits::Stop);
        adapter.select_source(&player());
        turn_on(&mut adapter, SPEAKERS);
        adapter.audio_mut().quit_app(PLAYER_PID);
        adapter.poll();
        adapter.poll();
        assert!(!adapter.snapshot().running);
        let quit = || NoticeMessage::SourceQuit {
            source: SourceName::Named("Player".into()),
        };
        assert_eq!(messages(&adapter), [quit()]);

        adapter.select_source(&player());
        assert_eq!(messages(&adapter), [quit()]);
    }

    // covers: S163
    #[test]
    fn picking_the_playing_source_again_keeps_the_speaker_and_pairing_notices() {
        let (mut adapter, fake, tv) = apple_tv_adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter
            .audio_mut()
            .fail_output(HEADPHONES, Some(BackendError::UnsupportedFormat));
        turn_on(&mut adapter, HEADPHONES);
        adapter.poll();
        let id = ap(&tv);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&tv, PairingEvent::PinRequested);
        adapter.poll();
        fake.pairing(
            &tv,
            PairingEvent::Failed {
                error: SessionError::new(ErrorKind::Unreachable),
                wrong_pin: false,
            },
        );
        adapter.poll();
        assert!(adapter.snapshot().running);
        let shown = messages(&adapter);
        assert_eq!(shown.len(), 2, "{shown:?}");

        adapter.select_source("system");
        assert_eq!(messages(&adapter), shown);
    }

    // covers: S246, S383
    #[test]
    fn zones_and_auto_connect_hold_airplay_speakers() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        adapter.new_zone("Downstairs").unwrap();
        let zone = adapter.snapshot().zones[0].clone();
        let mut members = zone.members.clone();
        members.sort();
        let mut expected = [key(SPEAKERS), ap(&kitchen)];
        expected.sort();
        assert_eq!(members, expected);
        adapter.toggle_zone(&zone.id);
        assert!(!adapter.snapshot().running, "both switched off");
        assert!(!adapter.snapshot().speaker(&ap(&kitchen)).unwrap().enabled);

        // Auto-connect: Kitchen switches on when it appears again.
        adapter.set_auto_connect(&ap(&kitchen), true);
        fake.gone(&kitchen);
        adapter.poll();
        fake.appear(&kitchen);
        adapter.poll();
        assert!(adapter.snapshot().speaker(&ap(&kitchen)).unwrap().enabled);
        assert!(adapter.snapshot().running);
    }

    /// The mock world at a launch: both outputs and the player app.
    fn launch_audio() -> MockBackend {
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        audio.connect_output(HEADPHONES, "Headphones");
        audio.add_app(PLAYER_PID, "player.exe");
        audio
    }

    /// The adapter at a launch over `audio`, with the settings in `file`.
    fn launch(audio: MockBackend, file: &std::path::Path) -> AudioAdapter<MockBackend> {
        let file = SettingsFile::at(file.to_path_buf());
        AudioAdapter::with_settings(audio, || "09.41".to_owned(), DebugLog::default(), file)
    }

    fn speaker_of(adapter: &AudioAdapter<MockBackend>, id: &str) -> Speaker {
        adapter.snapshot().speaker(id).cloned().expect("listed")
    }

    const LAST_MIX: &str = "mix:only:player.exe,browser.exe";

    /// The picker's IDs, in order.
    fn source_ids(adapter: &AudioAdapter<MockBackend>) -> Vec<String> {
        adapter
            .snapshot()
            .sources
            .into_iter()
            .map(|source| source.id)
            .collect()
    }

    /// A pick of `id` from the phone.
    fn phone_select(adapter: &mut AudioAdapter<MockBackend>, id: &str) {
        for action in phone_pick(adapter, id) {
            if let crate::remote::Action::Source { id } = action {
                adapter.select_source(&id);
            }
        }
    }

    // covers: S344
    #[test]
    fn a_chosen_mix_is_listed_first_under_the_apps_in_the_window_and_on_the_phone() {
        let mut adapter = adapter();
        adapter.audio.add_app(3000, "browser.exe");
        adapter.refresh_sources();
        adapter.toggle_mix_app("player.exe");
        adapter.toggle_mix_app("browser.exe");
        for mode in ["only", "all apps except"] {
            let ids = source_ids(&adapter);
            let mix = adapter.snapshot().source_id;
            assert_eq!(ids[..2], [SYSTEM_KEY.to_owned(), mix], "{mode}: {ids:?}");
            let phone: Vec<String> = page(&adapter)
                .sources
                .into_iter()
                .map(|source| source.id)
                .collect();
            assert_eq!(phone[..2], ids[..2], "{mode}: {phone:?}");
            adapter.set_mix_all_except(true);
        }
    }

    // covers: S354
    #[test]
    fn the_last_mix_is_kept_across_a_switch_and_a_relaunch_and_only_another_mix_replaces_it() {
        let path = test_dir("adapter-last-mix").join(settings::FILE_NAME);
        let world = || {
            let mut audio = launch_audio();
            audio.add_app(3000, "browser.exe");
            audio.add_app(4000, "chat.exe");
            audio.connect_input(MIC, "Interface (USB Audio)", "USB");
            audio
        };
        let mut adapter = launch(world(), &path);
        adapter.poll();
        adapter.toggle_mix_app("player.exe");
        adapter.toggle_mix_app("browser.exe");
        let once = |ids: &[String], id: &str| ids.iter().filter(|listed| *listed == id).count();
        assert_eq!(once(&source_ids(&adapter), LAST_MIX), 1, "in use");

        adapter.select_source(&player());
        let ids = source_ids(&adapter);
        assert_eq!(once(&ids, LAST_MIX), 1, "kept after a switch: {ids:?}");
        let at = ids.iter().position(|id| id == LAST_MIX).unwrap();
        assert_eq!(at, 1, "right after System, before the apps: {ids:?}");
        adapter.save_settings();

        let mut adapter = launch(world(), &path);
        adapter.poll();
        assert_eq!(
            once(&source_ids(&adapter), LAST_MIX),
            1,
            "kept across a relaunch"
        );
        phone_select(&mut adapter, LAST_MIX);
        assert_eq!(
            adapter.snapshot().source_id,
            LAST_MIX,
            "picked from the phone"
        );
        adapter.select_source(SYSTEM_KEY);
        assert_eq!(once(&source_ids(&adapter), LAST_MIX), 1);

        adapter.toggle_mix_app("browser.exe");
        adapter.toggle_mix_app("chat.exe");
        adapter.select_source(SYSTEM_KEY);
        let ids = source_ids(&adapter);
        assert_eq!(once(&ids, LAST_MIX), 0, "replaced: {ids:?}");
        assert_eq!(once(&ids, "mix:only:browser.exe,chat.exe"), 1, "{ids:?}");
    }

    // covers: S227 (a mix's quit notice names the app that ran last)
    #[test]
    fn a_mix_that_quits_names_the_app_that_ran_last() {
        let mut adapter = adapter();
        // Linux's Stop, which Windows no longer has (S142).
        adapter.set_when_source_quits(WhenSourceQuits::Stop);
        adapter.audio.add_app(3000, "browser.exe");
        adapter.refresh_sources();
        turn_on(&mut adapter, SPEAKERS);
        adapter.toggle_mix_app("player.exe");
        adapter.toggle_mix_app("browser.exe");
        assert!(adapter.snapshot().running);
        adapter.audio_mut().quit_app(3000);
        adapter.refresh_sources();
        adapter.audio_mut().quit_app(PLAYER_PID);
        for _ in 0..3 {
            adapter.audio.pass_mix_follow();
            adapter.poll();
        }
        assert!(!adapter.snapshot().running);
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::SourceQuit {
                source: SourceName::Named("Player".into()),
            }]
        );
    }

    // covers: S354, S344
    #[test]
    fn a_pick_of_the_mix_still_playing_clears_the_failed_switch_notice() {
        let mut adapter = adapter();
        adapter.audio.add_app(3000, "browser.exe");
        adapter.refresh_sources();
        turn_on(&mut adapter, SPEAKERS);
        adapter.toggle_mix_app("player.exe");
        adapter.toggle_mix_app("browser.exe");
        adapter.audio.refuse_next_capture(BackendError::DeviceGone);
        adapter.select_source(&player());
        assert_eq!(adapter.snapshot().source_id, LAST_MIX, "the mix plays on");
        assert_eq!(messages(&adapter).len(), 1, "the failed switch's notice");
        let started = captures(&adapter).len();

        adapter.select_source(LAST_MIX);
        assert!(messages(&adapter).is_empty());
        assert!(adapter.snapshot().running, "streaming goes on");
        assert_eq!(captures(&adapter).len(), started, "with no capture restart");
    }

    // covers: S354, S242
    #[test]
    fn a_pick_of_the_last_mix_captures_the_apps_that_run_and_with_none_fails_as_the_windows_pick() {
        let mut adapter = adapter();
        adapter.audio.add_app(3000, "browser.exe");
        adapter.refresh_sources();
        turn_on(&mut adapter, SPEAKERS);
        adapter.toggle_mix_app("player.exe");
        adapter.toggle_mix_app("browser.exe");
        adapter.select_source(SYSTEM_KEY);
        adapter.audio_mut().quit_app(3000);
        adapter.poll();

        let before = captures(&adapter).len();
        adapter.select_source(LAST_MIX);
        assert_eq!(adapter.snapshot().source_id, LAST_MIX);
        assert!(adapter.snapshot().running);
        let started: Vec<u32> = captures(&adapter)[before..]
            .iter()
            .map(|(_, pid)| *pid)
            .collect();
        assert_eq!(started, [PLAYER_PID], "the app gone is skipped");

        adapter.select_source(SYSTEM_KEY);
        adapter.audio_mut().quit_app(PLAYER_PID);
        adapter.poll();
        adapter.select_source(LAST_MIX);
        let window = messages(&adapter);
        assert!(
            matches!(window.as_slice(), [NoticeMessage::SourceNotRunning { .. }]),
            "{window:?}"
        );
        assert!(!adapter.snapshot().running);

        adapter.select_source(SYSTEM_KEY);
        adapter.set_running(true);
        phone_select(&mut adapter, LAST_MIX);
        assert_eq!(messages(&adapter), window, "the phone's pick fails alike");
        assert!(!adapter.snapshot().running);
    }

    // covers: S175
    #[test]
    fn offsets_of_an_absent_output_and_the_reference_survive_two_launches() {
        let dir = test_dir("adapter-offsets-kept");
        let path = dir.join(settings::FILE_NAME);
        let mut adapter = launch(reference_audio(), &path);
        adapter.poll();
        adapter.set_speaker_delay(&key("bluetooth"), -250.0);
        adapter.set_speaker_delay(&key("builtin"), 300.0);
        adapter.save_settings();
        adapter.audio.disconnect_output("bluetooth");
        adapter.poll();
        adapter.save_settings();

        let mut audio = reference_audio();
        audio.disconnect_output("bluetooth");
        let mut adapter = launch(audio, &path);
        adapter.poll();
        turn_on(&mut adapter, "builtin");
        turn_on(&mut adapter, "tv");
        for id in ["builtin", "tv"] {
            let params = adapter.audio.playing_params(id).expect("playing");
            assert_eq!(params.delay_frames, 0, "{id}: no stored offset held back");
        }
        adapter.save_settings();

        let (saved, _) = SettingsFile::at(path).load();
        assert_eq!(saved.outputs["bluetooth"].delay_ms, -250.0);
        assert_eq!(saved.outputs["builtin"].delay_ms, 300.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S175
    #[test]
    fn an_offset_set_on_an_output_unplugged_before_any_save_is_kept() {
        let dir = test_dir("adapter-offset-unplugged");
        let path = dir.join(settings::FILE_NAME);
        let mut adapter = launch(reference_audio(), &path);
        adapter.poll();
        adapter.set_speaker_delay(&key("bluetooth"), -250.0);
        adapter.audio.disconnect_output("bluetooth");
        adapter.poll();
        adapter.save_settings();

        let (saved, _) = SettingsFile::at(path).load();
        assert_eq!(saved.outputs["bluetooth"].delay_ms, -250.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S175
    #[test]
    fn a_delay_that_isnt_a_finite_number_leaves_the_stored_one() {
        let mut adapter = AudioAdapter::new(
            reference_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        let earbuds = key("bluetooth");
        adapter.set_speaker_delay(&earbuds, -250.0);
        for ms in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            adapter.set_speaker_delay(&earbuds, ms);
            assert_eq!(speaker_of(&adapter, &earbuds).delay_ms, Some(-250.0));
        }
    }

    // covers: S228
    #[test]
    fn a_renamed_speaker_keeps_its_name_across_a_restart_until_it_is_cleared() {
        let dir = test_dir("adapter-speaker-rename");
        let path = dir.join(settings::FILE_NAME);
        let mut adapter = launch(launch_audio(), &path);
        adapter.poll();
        adapter.rename_speaker(&key(SPEAKERS), "  Desk\nleft ");
        adapter.rename_speaker("lc:never-listed", "Ghost");
        let speakers = speaker_of(&adapter, &key(SPEAKERS));
        assert_eq!(speakers.name, "Desk left");
        assert_eq!(speakers.system_name, "Speakers");
        assert_eq!(speaker_of(&adapter, &key(HEADPHONES)).name, "Headphones");
        adapter.save_settings();

        let mut adapter = launch(launch_audio(), &path);
        adapter.poll();
        assert_eq!(speaker_of(&adapter, &key(SPEAKERS)).name, "Desk left");
        let (saved, _) = SettingsFile::at(path.clone()).load();
        assert_eq!(
            saved.speaker_names.len(),
            1,
            "a speaker never listed isn't named"
        );

        adapter.rename_speaker(&key(SPEAKERS), "");
        assert_eq!(speaker_of(&adapter, &key(SPEAKERS)).name, "Speakers");
        adapter.save_settings();
        let (saved, _) = SettingsFile::at(path).load();
        assert!(saved.speaker_names.is_empty(), "cleared, nothing is kept");
    }

    // covers: S212
    #[test]
    fn a_field_this_build_does_not_know_survives_a_load_and_a_save() {
        let dir = test_dir("adapter-unknown-field");
        let path = dir.join(settings::FILE_NAME);
        std::fs::write(
            &path,
            r#"{"version": 3, "master_volume": 40, "future_choice": {"on": true}}"#,
        )
        .unwrap();
        let mut adapter = launch(launch_audio(), &path);
        adapter.poll();
        adapter.rename_speaker(&key(SPEAKERS), "Desk");
        adapter.save_settings();
        let text = std::fs::read_to_string(&path).unwrap();
        let stored: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(stored["future_choice"], serde_json::json!({"on": true}));
        assert_eq!(stored["master_volume"], 40.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S286
    #[test]
    fn an_absent_zone_member_keeps_its_last_name_after_a_relaunch() {
        let dir = test_dir("adapter-zone-member-name");
        let path = dir.join(settings::FILE_NAME);
        let zoned = Settings {
            speaker_zones: vec![zone(vec![key(HEADPHONES)])],
            ..Settings::default()
        };
        SettingsFile::at(path.clone()).save(&zoned).unwrap();
        let mut adapter = launch(launch_audio(), &path);
        adapter.poll();
        adapter.save_settings();

        let mut audio = launch_audio();
        audio.disconnect_output(HEADPHONES);
        let mut adapter = launch(audio, &path);
        adapter.poll();
        let state = adapter.snapshot();
        let absent = state.absent_member(&key(HEADPHONES)).expect("absent");
        assert_eq!(absent.name, "Headphones");

        // A zone saved before the names were kept still loads.
        let older: SavedZone =
            serde_json::from_str(r#"{"id":"z","name":"Z","members":["lc:x"],"volume":50}"#)
                .unwrap();
        assert!(older.member_names.is_empty());
        let written = serde_json::to_string(&older).unwrap();
        assert!(!written.contains("member_names"), "left out while empty");
    }

    /// Saves a zone holding the USB DAC under [`DAC_PORT_1`], then launches
    /// again over `audio`, with the DAC moved while AudioSync was closed.
    fn relaunch_after_dac_moved(name: &str, audio: MockBackend) -> AudioAdapter<MockBackend> {
        let path = test_dir(name).join(settings::FILE_NAME);
        let mut before = launch_audio();
        before.connect_output_as(DAC_PORT_1, "USB DAC", OutputKind::Usb);
        let mut adapter = launch(before, &path);
        adapter.poll();
        turn_on(&mut adapter, DAC_PORT_1);
        adapter.new_zone("Desk").unwrap();
        adapter.poll();
        adapter.save_settings();
        let mut adapter = launch(audio, &path);
        adapter.poll();
        adapter
    }

    // covers: S286
    #[test]
    fn a_zone_member_moved_to_another_port_while_closed_keeps_its_zone() {
        let mut audio = launch_audio();
        audio.connect_output_as(DAC_PORT_2, "USB DAC", OutputKind::Usb);
        let adapter = relaunch_after_dac_moved("adapter-zone-dac-moved", audio);
        let members = &adapter.snapshot().zones[0].members;
        assert!(members.contains(&key(DAC_PORT_2)), "{members:?}");
        assert!(!members.contains(&key(DAC_PORT_1)), "no Not found row");
        assert!(enabled(&adapter, DAC_PORT_2));
    }

    // covers: S286
    #[test]
    fn a_zone_member_moved_while_closed_isnt_guessed_between_two_or_another_kind() {
        let mut audio = launch_audio();
        audio.connect_output_as(DAC_PORT_2, "USB DAC", OutputKind::Usb);
        audio.connect_output_as(DAC_PORT_3, "USB DAC", OutputKind::Usb);
        let adapter = relaunch_after_dac_moved("adapter-zone-dac-twins", audio);
        let members = &adapter.snapshot().zones[0].members;
        assert!(members.contains(&key(DAC_PORT_1)), "two could be it");

        let mut audio = launch_audio();
        audio.connect_output_as(DAC_PORT_2, "USB DAC", OutputKind::UsbHeadphones);
        let adapter = relaunch_after_dac_moved("adapter-zone-dac-kind", audio);
        let members = &adapter.snapshot().zones[0].members;
        assert!(members.contains(&key(DAC_PORT_1)), "another kind");
    }

    fn hidden_entry(adapter: &AudioAdapter<MockBackend>, id: &str) -> HiddenSpeaker {
        adapter
            .snapshot()
            .hidden
            .into_iter()
            .find(|hidden| hidden.id == id)
            .expect("in Hidden Speakers")
    }

    // covers: S360
    #[test]
    fn hiding_a_speaker_that_is_on_turns_it_off_and_lists_it_nowhere() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_delay(&key(SPEAKERS), 150.0);
        let kind = speaker_of(&adapter, &key(SPEAKERS)).kind;
        assert_eq!(playing(&adapter), [SPEAKERS]);

        adapter.hide_speaker(&key(SPEAKERS), "Speakers kind");
        let state = adapter.snapshot();
        assert!(state.speaker(&key(SPEAKERS)).is_none());
        assert!(playing(&adapter).is_empty(), "turned off first");
        assert!(!state.running);
        assert!(adapter.audio.enabled_outputs().is_empty());
        let entry = hidden_entry(&adapter, &key(SPEAKERS));
        assert_eq!(entry.name, "Speakers");
        assert_eq!(entry.kind_text, "Speakers kind");
        assert_eq!(entry.present, Some(kind));
        assert!(state.hidden_in(kind.is_this_pc()));
        let on = audiosync_remote::Command::Speaker {
            id: key(SPEAKERS),
            change: audiosync_remote::SpeakerChange {
                on: Some(true),
                ..Default::default()
            },
        };
        assert_eq!(
            crate::remote::actions(&on, &state, |_| true),
            Err(crate::remote::Refusal::UnknownSpeaker),
            "the Web Remote can't reach it"
        );

        adapter.hide_speaker(&key(SPEAKERS), "Speakers kind");
        assert_eq!(adapter.snapshot().hidden.len(), 1, "hiding twice keeps one");

        adapter.unhide_speaker(&key(SPEAKERS));
        let row = speaker_of(&adapter, &key(SPEAKERS));
        assert!(!row.enabled, "back off");
        assert_eq!(row.delay_ms, Some(150.0), "its delay was kept");
        assert!(adapter.snapshot().hidden.is_empty());
    }

    // covers: S384
    #[test]
    fn a_hidden_usb_speaker_moved_to_another_port_stays_hidden() {
        let mut adapter = adapter();
        plug_dac(&mut adapter, DAC_PORT_1);
        adapter.hide_speaker(&key(DAC_PORT_1), "USB");
        unplug(&mut adapter, DAC_PORT_1);
        plug_dac(&mut adapter, DAC_PORT_2);
        assert!(adapter.snapshot().speaker(&key(DAC_PORT_2)).is_none());
        let hidden = adapter.snapshot().hidden;
        assert_eq!(hidden.len(), 1, "no stale entry: {hidden:?}");
        assert_eq!(hidden[0].id, key(DAC_PORT_2));
        assert!(hidden[0].present.is_some());
    }

    // covers: S384
    #[test]
    fn a_nameless_output_under_a_new_id_is_a_new_speaker() {
        let mut adapter = adapter();
        adapter
            .audio_mut()
            .connect_nameless_output(DAC_PORT_1, OutputKind::Usb);
        adapter.poll();
        turn_on(&mut adapter, DAC_PORT_1);
        adapter.set_speaker_volume(&key(DAC_PORT_1), 35.0);
        adapter.new_zone("Desk").unwrap();
        unplug(&mut adapter, DAC_PORT_1);

        // Another device whose name can't be read either may be any device.
        adapter
            .audio_mut()
            .connect_nameless_output(DAC_PORT_2, OutputKind::Usb);
        adapter.poll();
        assert!(!enabled(&adapter, DAC_PORT_2));
        assert_eq!(adapter.audio.enabled_outputs(), [DAC_PORT_1]);
        assert_eq!(adapter.snapshot().zones[0].members, [key(DAC_PORT_1)]);
    }

    // covers: S384
    #[test]
    fn a_usb_speaker_only_renamed_keeps_its_name_in_another_port() {
        let mut adapter = adapter();
        plug_dac(&mut adapter, DAC_PORT_1);
        adapter.rename_speaker(&key(DAC_PORT_1), "Desk DAC");
        unplug(&mut adapter, DAC_PORT_1);
        plug_dac(&mut adapter, DAC_PORT_2);
        assert_eq!(speaker_of(&adapter, &key(DAC_PORT_2)).name, "Desk DAC");
    }

    // covers: S384
    #[test]
    fn a_usb_speaker_only_in_a_preset_stays_in_it_in_another_port() {
        let mut adapter = adapter();
        adapter.restore(Settings {
            speaker_presets: vec![saved_preset(&[(key(DAC_PORT_1), Some(40.0))])],
            ..Settings::default()
        });
        plug_dac(&mut adapter, DAC_PORT_1);
        unplug(&mut adapter, DAC_PORT_1);
        plug_dac(&mut adapter, DAC_PORT_2);
        let members: Vec<&str> = adapter.presets[0]
            .members
            .iter()
            .map(|member| member.key.as_str())
            .collect();
        assert_eq!(members, [key(DAC_PORT_2)]);
    }

    // covers: S152
    #[test]
    fn hidden_speakers_sort_numbers_by_value() {
        let mut adapter = adapter();
        adapter.restore(Settings {
            hidden_speakers: vec![
                hidden_cast(&cc("aa"), "Room 10"),
                hidden_cast(&cc("bb"), "Room 2"),
            ],
            ..Settings::default()
        });
        let names: Vec<String> = adapter
            .snapshot()
            .hidden
            .into_iter()
            .map(|h| h.name)
            .collect();
        assert_eq!(names, ["Room 2", "Room 10"]);
    }

    // covers: S360
    #[test]
    fn the_reference_output_cant_be_hidden() {
        let mut adapter = AudioAdapter::new(
            reference_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        adapter.poll();
        let reference = adapter
            .audio
            .outputs()
            .into_iter()
            .find(|output| output.is_reference)
            .expect("a reference");
        adapter.hide_speaker(&key(&reference.id), "Speakers");
        assert!(adapter.snapshot().speaker(&key(&reference.id)).is_some());
        assert!(adapter.snapshot().hidden.is_empty());
    }

    // covers: S360
    #[test]
    fn a_zone_switches_only_its_members_that_arent_hidden() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        adapter.new_zone("Desk").unwrap();
        adapter.hide_speaker(&key(HEADPHONES), "Headphones");
        adapter.set_speaker_enabled(&key(SPEAKERS), false);
        let zone = adapter.snapshot().zones[0].id.clone();

        adapter.toggle_zone(&zone);
        assert_eq!(adapter.audio.enabled_outputs(), [SPEAKERS]);
        assert_eq!(playing(&adapter), [SPEAKERS]);
    }

    // covers: S360
    #[test]
    fn a_hidden_auto_connect_speaker_isnt_turned_on_when_it_appears() {
        let mut adapter = adapter();
        adapter.set_auto_connect(&key(HEADPHONES), true);
        adapter.hide_speaker(&key(HEADPHONES), "Headphones");
        adapter.audio_mut().disconnect_output(HEADPHONES);
        adapter.poll();
        assert_eq!(hidden_entry(&adapter, &key(HEADPHONES)).present, None);
        adapter.audio_mut().connect_output(HEADPHONES, "Headphones");
        adapter.poll();
        assert!(adapter.snapshot().speaker(&key(HEADPHONES)).is_none());
        assert!(hidden_entry(&adapter, &key(HEADPHONES)).present.is_some());
        assert!(!adapter.snapshot().running);
        assert!(adapter.audio.enabled_outputs().is_empty());

        adapter.unhide_speaker(&key(HEADPHONES));
        let row = speaker_of(&adapter, &key(HEADPHONES));
        assert!(!row.enabled);
        assert!(row.auto_connect, "its mark was kept");
    }

    // covers: S360
    #[test]
    fn a_hidden_airplay_speaker_stays_hidden_when_it_appears_again() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        adapter.set_auto_connect(&ap(&kitchen), true);
        fake.take_calls();

        adapter.hide_speaker(&ap(&kitchen), "AirPlay");
        assert!(!adapter.is_airplay_enabled(&id_of(&kitchen)));
        assert!(adapter.snapshot().speaker(&ap(&kitchen)).is_none());
        fake.gone(&kitchen);
        adapter.poll();
        let entry = hidden_entry(&adapter, &ap(&kitchen));
        assert_eq!((entry.name.as_str(), entry.present), ("Kitchen", None));
        fake.take_calls();

        fake.appear(&kitchen);
        adapter.poll();
        assert!(adapter.snapshot().speaker(&ap(&kitchen)).is_none());
        assert_eq!(
            hidden_entry(&adapter, &ap(&kitchen)).present,
            Some(SpeakerKind::AirPlay)
        );
        assert!(
            !fake
                .take_calls()
                .iter()
                .any(|call| matches!(call, Call::Add { .. })),
            "auto-connect skips it"
        );
        assert!(!adapter.snapshot().running);
    }

    // covers: S360
    #[test]
    fn a_hidden_cast_speaker_stays_hidden_when_it_announces_again() {
        let (mut adapter, fake) = cast_adapter();
        adapter.hide_speaker(&cc(CAST_KITCHEN), "Google Cast");
        assert!(adapter.snapshot().speaker(&cc(CAST_KITCHEN)).is_none());
        fake.announce(CAST_KITCHEN, "Kitchen", DEVICE_PORT);
        adapter.poll();
        assert!(adapter.snapshot().speaker(&cc(CAST_KITCHEN)).is_none());
        assert!(adapter.snapshot().speaker(&cc(CAST_LIVING)).is_some());
        let entry = hidden_entry(&adapter, &cc(CAST_KITCHEN));
        assert_eq!(entry.present, Some(SpeakerKind::Cast));
        assert_eq!(entry.kind_text, "Google Cast");
    }

    // covers: S360
    #[test]
    fn hidden_speakers_survive_a_restart_with_what_was_set_for_them() {
        let dir = test_dir("adapter-hidden-speakers");
        let path = dir.join(settings::FILE_NAME);
        let mut adapter = launch(launch_audio(), &path);
        adapter.poll();
        turn_on(&mut adapter, HEADPHONES);
        adapter.set_speaker_delay(&key(HEADPHONES), 120.0);
        adapter.hide_speaker(&key(HEADPHONES), "Headphones kind");
        adapter.save_settings();
        let (saved, _) = SettingsFile::at(path.clone()).load();
        assert_eq!(
            saved.hidden_speakers,
            [SavedHidden {
                key: key(HEADPHONES),
                name: "Headphones".into(),
                kind: "Headphones kind".into(),
            }]
        );

        let mut adapter = launch(launch_audio(), &path);
        adapter.poll();
        assert!(adapter.snapshot().speaker(&key(HEADPHONES)).is_none());
        assert!(adapter.audio.enabled_outputs().is_empty());
        adapter.unhide_speaker(&key(HEADPHONES));
        let row = speaker_of(&adapter, &key(HEADPHONES));
        assert!(!row.enabled);
        assert_eq!(row.delay_ms, Some(120.0));
        adapter.save_settings();
        let (saved, _) = SettingsFile::at(path).load();
        assert!(saved.hidden_speakers.is_empty());
    }

    // covers: S360
    #[test]
    fn a_speaker_saved_on_and_hidden_isnt_turned_on_at_a_launch() {
        let dir = test_dir("adapter-hidden-saved-on");
        let path = dir.join(settings::FILE_NAME);
        let mut adapter = launch(launch_audio(), &path);
        adapter.poll();
        turn_on(&mut adapter, SPEAKERS);
        adapter.save_settings();
        let (mut saved, _) = SettingsFile::at(path.clone()).load();
        saved.hidden_speakers.push(SavedHidden {
            key: key(SPEAKERS),
            name: "Speakers".into(),
            kind: String::new(),
        });
        SettingsFile::at(path.clone()).save(&saved).unwrap();

        let mut adapter = launch(launch_audio(), &path);
        adapter.poll();
        assert!(adapter.audio.enabled_outputs().is_empty());
        assert!(!adapter.snapshot().running);
    }

    // covers: S228
    #[test]
    fn a_speaker_gone_mid_rename_still_takes_the_typed_name() {
        let dir = test_dir("adapter-speaker-rename-gone");
        let mut adapter = launch(launch_audio(), &dir.join(settings::FILE_NAME));
        adapter.poll();
        unplug(&mut adapter, HEADPHONES);
        assert!(adapter.snapshot().speaker(&key(HEADPHONES)).is_none());
        adapter.rename_speaker(&key(HEADPHONES), "Studio cans");

        adapter.audio_mut().connect_output(HEADPHONES, "Headphones");
        adapter.poll();
        let headphones = speaker_of(&adapter, &key(HEADPHONES));
        assert_eq!(headphones.name, "Studio cans");
        assert_eq!(headphones.system_name, "Headphones");
    }

    // covers: S212
    #[test]
    fn the_users_choices_survive_a_restart_without_streaming() {
        let dir = test_dir("adapter-settings-restart");
        let path = dir.join(settings::FILE_NAME);
        let mut adapter = launch(launch_audio(), &path);
        adapter.poll();
        assert!(!path.exists(), "nothing changed, nothing written");

        adapter.select_source(&player());
        adapter.set_master_volume(70.0);
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_volume(&key(SPEAKERS), 35.0);
        adapter.set_speaker_delay(&key(SPEAKERS), 240.0);
        adapter.set_speaker_delay(&key(HEADPHONES), 15.0);
        adapter.new_zone("Desk").expect("made");
        let mut equalizer = EqSettings {
            enabled: true,
            ..EqSettings::default()
        };
        equalizer.gains_db[0] = 4.5;
        adapter.set_equalizer(equalizer);
        let curves = vec![UserCurve {
            name: "Desk".into(),
            gains_db: equalizer.gains_db,
        }];
        adapter.set_equalizer_curves(curves.clone());
        adapter.set_view_settings(ViewSettings {
            show_virtual_devices: true,
            presets_list_open: true,
            appearance: ui_model::Appearance::Light,
            window: None,
            guide: Some(ui_model::WindowPlace {
                x: -1500,
                y: 120,
                size: Some((700.0, 500.0)),
            }),
            remote: crate::remote::RemoteSettings {
                on: true,
                port: 8123,
            },
            check_updates_automatically: false,
            last_update_check: Some(1_800_000_000),
            update_record: None,
        });
        assert!(adapter.snapshot().running);
        adapter.poll();
        let zones = adapter.snapshot().zones;

        // The app quits while streaming, and starts again with the player
        // running under a new process ID.
        let mut audio = launch_audio();
        audio.quit_app(PLAYER_PID);
        audio.add_app(PLAYER_PID + 7, "player.exe");
        let mut adapter = launch(audio, &path);
        let state = adapter.snapshot();
        assert!(!state.running, "a launch doesn't start streaming by itself");
        assert_eq!(
            state.source_id,
            format!("app:{}:player.exe", PLAYER_PID + 7)
        );
        assert_eq!(state.master_volume, 70.0);
        let speakers = speaker_of(&adapter, &key(SPEAKERS));
        assert!(speakers.enabled);
        assert_eq!(speakers.volume, 35.0);
        assert_eq!(speakers.delay_ms, Some(240.0));
        let headphones = speaker_of(&adapter, &key(HEADPHONES));
        assert!(!headphones.enabled);
        assert_eq!(headphones.delay_ms, Some(15.0));
        assert_eq!(state.zones, zones);
        assert_eq!(state.equalizer, equalizer);
        assert_eq!(state.equalizer_curves, curves);
        assert!(adapter.view_settings().show_virtual_devices);
        assert!(adapter.view_settings().presets_list_open);
        assert_eq!(
            adapter.view_settings().appearance,
            ui_model::Appearance::Light
        );
        assert_eq!(
            adapter.view_settings().remote,
            crate::remote::RemoteSettings {
                on: true,
                port: 8123
            }
        );
        assert_eq!(
            adapter.view_settings().guide,
            Some(ui_model::WindowPlace {
                x: -1500,
                y: 120,
                size: Some((700.0, 500.0)),
            })
        );

        // A new zone gets the next number, and streaming starts from the
        // saved speakers when the user asks.
        adapter.new_zone("Two").expect("made");
        assert_eq!(adapter.snapshot().zones[1].id, "zone:2");
        adapter.set_running(true);
        assert_eq!(playing(&adapter), [SPEAKERS]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The PC's own speakers (the reference), a Bluetooth speaker and a TV,
    /// as at a launch.
    // covers: S362
    #[test]
    fn a_calibration_that_cant_run_says_why_and_leaves_the_delay() {
        let mut adapter = AudioAdapter::new(
            reference_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        let earbuds = key("bluetooth");
        adapter.set_speaker_delay(&earbuds, 80.0);
        adapter.start_calibration(&earbuds);
        let state = adapter.snapshot();
        assert_eq!(
            state.calibration.speaker_id.as_deref(),
            Some(earbuds.as_str())
        );
        assert_eq!(
            state.calibration.phase,
            calibration::Phase::Failed(calibration::Failure::NotPlaying(
                calibration::Missing::STREAMING
            ))
        );
        assert!(!state.calibration.busy);
        // Streaming, but the mock has no microphone: refused before the
        // music fades, and nothing holds the outputs.
        turn_on(&mut adapter, "builtin");
        turn_on(&mut adapter, "bluetooth");
        adapter.start_calibration(&earbuds);
        let state = adapter.snapshot();
        assert_eq!(
            state.calibration.phase,
            calibration::Phase::Failed(calibration::Failure::NoMicrophone)
        );
        assert!(!state.calibration.busy);
        assert_eq!(speaker_of(&adapter, &earbuds).delay_ms, Some(80.0));
        // The reference itself has nothing to calibrate.
        adapter.start_calibration(&key("builtin"));
        assert_eq!(
            adapter.snapshot().calibration.phase,
            calibration::Phase::Failed(calibration::Failure::NoReference)
        );
        // A delay set by hand takes the line about that speaker away.
        adapter.start_calibration(&earbuds);
        adapter.set_speaker_delay(&earbuds, 90.0);
        assert_eq!(
            adapter.snapshot().calibration.phase,
            calibration::Phase::Idle
        );
    }

    // covers: S395
    #[test]
    fn a_delay_step_past_the_maximum_keeps_the_calibrations_line() {
        let mut adapter = AudioAdapter::new(
            reference_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        let earbuds = key("bluetooth");
        adapter.set_speaker_delay(&earbuds, 20_000.0);
        adapter.start_calibration(&earbuds);
        let line = adapter.snapshot().calibration.phase;
        assert_ne!(line, calibration::Phase::Idle);
        // The window's + step asks for 20 010 ms, the web remote's for the
        // 20 000 ms it already has; neither changes the offset.
        adapter.set_speaker_delay(&earbuds, 20_010.0);
        adapter.set_speaker_delay(&earbuds, 20_000.0);
        assert_eq!(adapter.snapshot().calibration.phase, line);
        assert_eq!(speaker_of(&adapter, &earbuds).delay_ms, Some(20_000.0));
    }

    // covers: S395
    #[test]
    fn a_calibrations_line_goes_once_its_speaker_is_turned_off() {
        let mut adapter = AudioAdapter::new(
            reference_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        turn_on(&mut adapter, "builtin");
        turn_on(&mut adapter, "bluetooth");
        adapter.start_calibration(&key("bluetooth"));
        assert_ne!(
            adapter.snapshot().calibration.phase,
            calibration::Phase::Idle
        );
        adapter.set_speaker_enabled(&key("bluetooth"), false);
        adapter.poll();
        assert_eq!(
            adapter.snapshot().calibration.phase,
            calibration::Phase::Idle
        );
    }

    // covers: S395
    #[test]
    fn a_calibrations_line_stays_while_its_speaker_drops_out_of_the_list_for_a_poll() {
        let mut adapter = AudioAdapter::new(
            reference_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        turn_on(&mut adapter, "builtin");
        turn_on(&mut adapter, "bluetooth");
        adapter.start_calibration(&key("bluetooth"));
        let line = adapter.snapshot().calibration.phase;
        assert_ne!(line, calibration::Phase::Idle);
        unplug(&mut adapter, "bluetooth");
        adapter
            .audio_mut()
            .connect_output_as("bluetooth", "Earbuds", OutputKind::Bluetooth);
        adapter.poll();
        assert_eq!(adapter.snapshot().calibration.phase, line);
        adapter.set_speaker_enabled(&key("bluetooth"), false);
        adapter.poll();
        assert_eq!(
            adapter.snapshot().calibration.phase,
            calibration::Phase::Idle
        );
    }

    // covers: S238
    #[test]
    fn calibrate_all_applies_every_clear_row_at_once_and_one_undo_puts_them_back() {
        let mut adapter = AudioAdapter::new(
            reference_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        for id in ["builtin", "bluetooth", "tv"] {
            turn_on(&mut adapter, id);
        }
        adapter.set_speaker_delay(&key("bluetooth"), 80.0);
        adapter.set_speaker_delay(&key("tv"), -20.0);
        let (sheet, members, rate) = crate::audio::calibrate_all::tests::local_sheet(&[
            ("builtin", 0.0, 2010.0),
            ("bluetooth", 80.0, 2190.0),
            ("tv", -20.0, 1950.0),
        ]);
        let measured: Vec<(String, f64)> = sheet
            .rows()
            .iter()
            .filter_map(|row| match row.state {
                RowState::Certain(m) => {
                    let id = row.id.strip_prefix("local:").expect("a local row");
                    Some((key(id), m.new_ms.round()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(measured.len(), 2, "both speakers were measured clearly");
        adapter.calibrate_all.sheet = Some(KeptSheet {
            sheet,
            members,
            rate,
            microphone: None,
            failure: None,
            again_ended: None,
            applied: None,
            airplay_adjustment: None,
            undone: false,
        });
        let shown = adapter.snapshot().calibrate_all.sheet.expect("results");
        assert!(shown.can_apply && !shown.can_undo);

        adapter.apply_calibrate_all();
        for (id, ms) in &measured {
            assert_eq!(speaker_of(&adapter, id).delay_ms, Some(*ms));
        }
        // The stored delays are what Apply wrote, so the results and Undo stay.
        adapter.poll();
        let shown = adapter.snapshot().calibrate_all.sheet.expect("results");
        assert!(shown.applied && shown.can_undo && !shown.can_apply);

        adapter.undo_calibrate_all();
        assert_eq!(speaker_of(&adapter, &key("bluetooth")).delay_ms, Some(80.0));
        assert_eq!(speaker_of(&adapter, &key("tv")).delay_ms, Some(-20.0));
        let shown = adapter.snapshot().calibrate_all.sheet.expect("results");
        assert!(shown.undone && !shown.can_undo && !shown.can_apply);
    }

    // covers: S238
    #[test]
    fn a_speaker_that_leaves_after_apply_keeps_its_delay_and_undo_stays() {
        let mut adapter = AudioAdapter::new(
            reference_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        for id in ["builtin", "tv"] {
            turn_on(&mut adapter, id);
        }
        adapter.set_speaker_delay(&key("tv"), -20.0);
        keep(
            &mut adapter,
            crate::audio::calibrate_all::tests::local_sheet(&[
                ("builtin", 0.0, 2010.0),
                ("tv", -20.0, 1950.0),
            ]),
        );
        adapter.apply_calibrate_all();
        let applied = speaker_of(&adapter, &key("tv")).delay_ms;
        assert_ne!(applied, Some(-20.0));

        adapter.audio_mut().disconnect_output("tv");
        adapter.poll();
        assert!(adapter.snapshot().speaker(&key("tv")).is_none());
        let shown = adapter.snapshot().calibrate_all.sheet.expect("results");
        assert!(shown.can_undo, "a speaker that leaves withdraws nothing");
        adapter
            .audio_mut()
            .connect_output_as("tv", "TV", OutputKind::Hdmi);
        adapter.poll();
        assert_eq!(speaker_of(&adapter, &key("tv")).delay_ms, applied);
        assert!(
            adapter
                .snapshot()
                .calibrate_all
                .sheet
                .expect("results")
                .can_undo
        );

        adapter.undo_calibrate_all();
        assert_eq!(speaker_of(&adapter, &key("tv")).delay_ms, Some(-20.0));
    }

    // covers: S238, S395
    #[test]
    fn a_measured_delay_changed_before_apply_keeps_the_results_and_apply_writes_nothing() {
        let mut adapter = AudioAdapter::new(
            reference_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        for id in ["builtin", "bluetooth"] {
            turn_on(&mut adapter, id);
        }
        adapter.set_speaker_delay(&key("bluetooth"), 80.0);
        let (sheet, members, rate) = crate::audio::calibrate_all::tests::local_sheet(&[
            ("builtin", 0.0, 2010.0),
            ("bluetooth", 80.0, 2190.0),
        ]);
        adapter.calibrate_all.sheet = Some(KeptSheet {
            sheet,
            members,
            rate,
            microphone: None,
            failure: None,
            again_ended: None,
            applied: None,
            airplay_adjustment: None,
            undone: false,
        });
        adapter.poll();
        assert!(adapter.snapshot().calibrate_all.sheet.is_some());

        adapter.set_speaker_delay(&key("bluetooth"), 95.0);
        adapter.poll();
        let shown = adapter
            .snapshot()
            .calibrate_all
            .sheet
            .expect("the results stay");
        assert!(shown.rows[1].can_measure_again);

        adapter.apply_calibrate_all();
        let state = adapter.snapshot().calibrate_all;
        assert!(state.sheet.is_some_and(|sheet| !sheet.applied));
        assert_eq!(
            state.phase,
            AllPhase::Stale,
            "Apply would undo the new delay"
        );
        assert_eq!(speaker_of(&adapter, &key("bluetooth")).delay_ms, Some(95.0));
    }

    // covers: S238
    #[test]
    fn calibrate_all_results_stay_once_the_reference_changes_before_apply() {
        let mut audio = reference_audio();
        audio.connect_output_as("builtin2", "Headphones", OutputKind::BuiltIn);
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        for id in ["builtin", "bluetooth", "builtin2"] {
            turn_on(&mut adapter, id);
        }
        adapter.set_speaker_delay(&key("bluetooth"), 80.0);
        keep(
            &mut adapter,
            crate::audio::calibrate_all::tests::local_sheet(&[
                ("builtin", 0.0, 2010.0),
                ("bluetooth", 80.0, 2190.0),
            ]),
        );
        adapter.poll();
        assert!(adapter.snapshot().calibrate_all.sheet.is_some());

        // Its endpoint disabled in Windows Sound, the other built-in output
        // becomes the reference (S174).
        unplug(&mut adapter, "builtin");
        // Apply and Measure Again say why they refuse, so the results stay.
        assert!(adapter.snapshot().calibrate_all.sheet.is_some());
        adapter.apply_calibrate_all();
        let state = adapter.snapshot().calibrate_all;
        assert!(state.sheet.is_some_and(|sheet| !sheet.applied));
        assert_eq!(state.phase, AllPhase::Stale);
        assert_eq!(speaker_of(&adapter, &key("bluetooth")).delay_ms, Some(80.0));

        adapter.measure_again(1);
        assert!(matches!(
            adapter.snapshot().calibrate_all.phase,
            AllPhase::AgainFailed(_, Failure::NoReference)
        ));
    }

    // covers: S238
    #[test]
    fn an_apply_before_the_next_poll_writes_nothing_once_the_reference_changed() {
        let mut audio = reference_audio();
        audio.connect_output_as("builtin2", "Headphones", OutputKind::BuiltIn);
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        for id in ["builtin", "bluetooth", "builtin2"] {
            turn_on(&mut adapter, id);
        }
        adapter.set_speaker_delay(&key("bluetooth"), 80.0);
        keep(
            &mut adapter,
            crate::audio::calibrate_all::tests::local_sheet(&[
                ("builtin", 0.0, 2010.0),
                ("bluetooth", 80.0, 2190.0),
            ]),
        );
        adapter.poll();
        assert!(adapter.snapshot().calibrate_all.sheet.is_some());

        // Listing the devices again by hand takes the change in between polls.
        adapter.audio_mut().disconnect_output("builtin");
        adapter.refresh_devices();
        adapter.apply_calibrate_all();
        let state = adapter.snapshot().calibrate_all;
        assert!(state.sheet.is_some_and(|sheet| !sheet.applied));
        assert_eq!(state.phase, AllPhase::Stale);
        assert_eq!(speaker_of(&adapter, &key("bluetooth")).delay_ms, Some(80.0));
    }

    // covers: S238
    #[test]
    fn apply_writes_nothing_once_the_reference_is_gone() {
        let mut adapter = AudioAdapter::new(
            reference_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        for id in ["builtin", "bluetooth"] {
            turn_on(&mut adapter, id);
        }
        adapter.set_speaker_delay(&key("bluetooth"), 80.0);
        keep(
            &mut adapter,
            crate::audio::calibrate_all::tests::local_sheet(&[
                ("builtin", 0.0, 2010.0),
                ("bluetooth", 80.0, 2190.0),
            ]),
        );
        adapter.poll();
        assert!(adapter.snapshot().calibrate_all.sheet.is_some());

        adapter.audio_mut().disconnect_output("builtin");
        adapter.refresh_devices();
        assert_eq!(adapter.audio.calibration_engine().reference, None);
        adapter.apply_calibrate_all();
        let state = adapter.snapshot().calibrate_all;
        assert!(state.sheet.is_some_and(|sheet| !sheet.applied));
        assert_eq!(state.phase, AllPhase::Stale);
        assert_eq!(speaker_of(&adapter, &key("bluetooth")).delay_ms, Some(80.0));
    }

    /// Sets the L_s the kept results' AirPlay rows were read with.
    fn read_with_sender(adapter: &mut AudioAdapter<MockBackend>, sender_ms: f64) {
        let kept = adapter.calibrate_all.sheet.as_mut().expect("results");
        for member in &mut kept.members {
            if member.class == Class::AirPlay {
                member.sender_ms = sender_ms;
            }
        }
    }

    fn applied_airplay_ms(adapter: &AudioAdapter<MockBackend>) -> f64 {
        adapter
            .calibrate_all
            .sheet
            .as_ref()
            .and_then(|kept| kept.applied.as_ref())
            .and_then(|applied| applied.changes.iter().find(|c| c.target == Target::AirPlay))
            .expect("an AirPlay change")
            .new_ms
    }

    // covers: S238
    #[test]
    fn a_sender_latency_that_moves_before_apply_keeps_the_results_and_applies_the_runs_l() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        let fake = FakeAirPlay::new();
        adapter.audio_mut().set_airplay(fake.link(), None);
        fake.set_latency(std::time::Duration::from_millis(2000));
        adapter.poll();
        adapter.audio.set_airplay_adjustment(100.0);
        keep(
            &mut adapter,
            crate::audio::calibrate_all::tests::sheet_of(&[
                (Class::Local, SPEAKERS, Some(0.0), 2010.0),
                (Class::Local, HEADPHONES, Some(0.0), 2060.0),
                (Class::AirPlay, "kitchen", Some(2100.0), 2150.0),
            ]),
        );
        read_with_sender(&mut adapter, 2000.0);

        fake.set_latency(std::time::Duration::from_millis(2100));
        adapter.poll();
        assert_eq!(adapter.audio.airplay_sender_latency_ms(), Some(2100.0));
        let shown = adapter.snapshot().calibrate_all.sheet.expect("results");
        assert!(shown.can_apply, "the user changed nothing, only L_s moved");

        adapter.apply_calibrate_all();
        let wanted = applied_airplay_ms(&adapter);
        assert_eq!(
            adapter.audio.airplay_adjustment(),
            100.0 + (wanted - 2100.0),
            "A moves by what the run measured against its own L"
        );
    }

    // covers: S238
    #[test]
    fn an_airplay_delay_clamped_at_0_applies_against_the_runs_sender_latency() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        let fake = FakeAirPlay::new();
        adapter.audio_mut().set_airplay(fake.link(), None);
        adapter.poll();
        assert_eq!(adapter.audio.airplay_sender_latency_ms(), Some(1750.0));
        adapter.audio.set_airplay_adjustment(-2000.0);
        assert_eq!(adapter.snapshot().airplay_delay_ms, Some(0.0));
        keep(
            &mut adapter,
            crate::audio::calibrate_all::tests::sheet_of(&[
                (Class::Local, SPEAKERS, Some(0.0), 2010.0),
                (Class::Local, HEADPHONES, Some(0.0), 2060.0),
                (Class::AirPlay, "kitchen", Some(0.0), 2310.0),
            ]),
        );
        read_with_sender(&mut adapter, 1750.0);

        fake.set_latency(std::time::Duration::from_millis(1800));
        adapter.poll();
        adapter.apply_calibrate_all();
        assert_eq!(applied_airplay_ms(&adapter), 300.0);
        assert_eq!(adapter.audio.airplay_adjustment(), -1450.0);
    }

    // covers: S238, S255
    #[test]
    fn an_off_airplay_row_first_in_a_zone_leaves_apply_on_the_measured_rows_l_s() {
        let mut adapter = AudioAdapter::new(
            reference_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        turn_on(&mut adapter, "builtin");
        assert_eq!(adapter.audio.airplay_sender_latency_ms(), None);
        let base = adapter.audio.airplay_adjustment_base_ms();
        // The A that gives the measured row's L of 2000 ms.
        adapter.audio.set_airplay_adjustment(2000.0 - base);
        keep(
            &mut adapter,
            crate::audio::calibrate_all::tests::zone_sheet_with_an_off_airplay_row_first(base),
        );
        adapter.apply_calibrate_all();
        assert_eq!(
            adapter.audio.airplay_adjustment(),
            applied_airplay_ms(&adapter) - base
        );
    }

    /// Keeps a run's results, its reference row's output made the reference
    /// of S174 (built in), since a run starts only with one, read with the
    /// AirPlay adjustment set now.
    fn keep(
        adapter: &mut AudioAdapter<MockBackend>,
        (sheet, mut members, rate): (Sheet, Vec<Member>, u32),
    ) {
        for member in &mut members {
            member.adjustment_ms = adapter.audio.airplay_adjustment();
        }
        let reference = members[0].id.clone();
        let name = adapter.output_name(&reference);
        adapter
            .audio_mut()
            .connect_output_as(&reference, &name, OutputKind::BuiltIn);
        adapter.refresh_devices();
        adapter.calibrate_all.sheet = Some(KeptSheet {
            sheet,
            members,
            rate,
            microphone: None,
            failure: None,
            again_ended: None,
            applied: None,
            airplay_adjustment: None,
            undone: false,
        });
    }

    // covers: S181, S237
    #[test]
    fn calibrate_alls_airplay_line_shows_the_extra_delay_as_its_field_does() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.audio.set_airplay_adjustment(78.0);
        keep(
            &mut adapter,
            crate::audio::calibrate_all::tests::sheet_of(&[
                (Class::Local, SPEAKERS, Some(0.0), 2010.0),
                (Class::Local, HEADPHONES, Some(0.0), 2060.0),
                (Class::AirPlay, "kitchen", Some(278.0), 2110.0),
            ]),
        );
        read_with_sender(&mut adapter, 200.0);
        let measured = adapter
            .calibrate_all
            .sheet
            .as_ref()
            .and_then(|kept| kept.sheet.airplay().copied())
            .expect("an AirPlay line");
        let shown = adapter
            .snapshot()
            .calibrate_all
            .sheet
            .expect("results")
            .airplay
            .expect("an AirPlay line");
        assert_eq!(measured.old_ms, Some(278.0), "the run reads L");
        assert!(measured.new_ms.is_some(), "a certain AirPlay row");
        assert_eq!(shown.old_ms, Some(78.0));
        assert_eq!(shown.new_ms, measured.new_ms.map(|ms| ms - 200.0));
    }

    // The Mac's againEnded(name, .failed(failure)) (AppDelegate+CalibrateAll.swift:260-262).
    #[test]
    fn a_measure_again_that_fails_midway_names_its_speaker_and_why() {
        let mut adapter = AudioAdapter::new(
            reference_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        for id in ["builtin", "bluetooth"] {
            turn_on(&mut adapter, id);
        }
        let (sheet, members, rate) = crate::audio::calibrate_all::tests::local_sheet(&[
            ("builtin", 0.0, 2010.0),
            ("bluetooth", 0.0, 2190.0),
        ]);
        keep(&mut adapter, (sheet, members.clone(), rate));
        let name = adapter.member_name(&members[1]);
        for sheet in [
            None,
            Some(
                crate::audio::calibrate_all::tests::local_sheet(&[
                    ("builtin", 0.0, 2010.0),
                    ("bluetooth", 0.0, 2190.0),
                ])
                .0,
            ),
        ] {
            adapter.calibrate_all.phase = AllPhase::Idle;
            adapter.finish_calibrate_all(
                Finished {
                    sheet,
                    failure: Some(Failure::MicrophoneSkipped),
                },
                Some(1),
                members.clone(),
                rate,
                None,
            );
            let phase = format!("{:?}", adapter.snapshot().calibrate_all.phase);
            assert!(
                phase.contains(&name) && phase.contains("MicrophoneSkipped"),
                "{phase}"
            );
        }
    }

    // A run that stopped midway keeps its rows but ends the sheet, so no
    // row offers Measure Again (CalibrateAllFlow.swift:174, read with the
    // run's end in AppDelegate+CalibrateAll.swift:248-254).
    #[test]
    fn a_run_that_fails_midway_offers_no_measure_again() {
        let mut adapter = AudioAdapter::new(
            reference_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        for id in ["builtin", "bluetooth"] {
            turn_on(&mut adapter, id);
        }
        let (sheet, members, rate) = crate::audio::calibrate_all::tests::local_sheet(&[
            ("builtin", 0.0, 2010.0),
            ("bluetooth", 0.0, 2190.0),
        ]);
        adapter.finish_calibrate_all(
            Finished {
                sheet: Some(sheet),
                failure: Some(Failure::MicrophoneSkipped),
            },
            None,
            members,
            rate,
            None,
        );
        let shown = adapter
            .snapshot()
            .calibrate_all
            .sheet
            .expect("the rows stay");
        assert!(shown.rows.iter().all(|row| !row.can_measure_again));
    }

    // covers: S238
    #[test]
    fn undo_puts_back_a_cast_speaker_without_a_stored_offset_as_none() {
        let (mut adapter, _) = cast_adapter();
        keep(
            &mut adapter,
            crate::audio::calibrate_all::tests::sheet_of(&[
                (Class::Local, SPEAKERS, Some(0.0), 2010.0),
                (Class::Local, HEADPHONES, Some(0.0), 2060.0),
                (Class::Cast, CAST_KITCHEN, None, 3100.0),
            ]),
        );
        let offset = |adapter: &AudioAdapter<MockBackend>| {
            adapter
                .audio
                .cast_speakers()
                .into_iter()
                .find(|cast| cast.id == CAST_KITCHEN)
                .map(|cast| cast.offset_ms)
        };
        adapter.apply_calibrate_all();
        assert!(offset(&adapter).is_some_and(|ms| ms > 0.0));
        assert_ne!(speaker_of(&adapter, &key(HEADPHONES)).delay_ms, Some(0.0));

        adapter.undo_calibrate_all();
        // An offset of 0 is none: the next run searches for the speaker
        // again from the core's cap.
        assert_eq!(offset(&adapter), Some(0.0));
        assert_eq!(speaker_of(&adapter, &cc(CAST_KITCHEN)).delay_ms, Some(0.0));
        assert_eq!(speaker_of(&adapter, &key(HEADPHONES)).delay_ms, Some(0.0));
    }

    // covers: S238
    #[test]
    fn apply_without_a_sender_stores_the_airplay_delay_for_the_next_one() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        // The A that gives the row's L of 2000 ms against the default L_s.
        adapter.audio.set_airplay_adjustment(250.0);
        keep(
            &mut adapter,
            crate::audio::calibrate_all::tests::sheet_of(&[
                (Class::Local, SPEAKERS, Some(0.0), 2010.0),
                (Class::Local, HEADPHONES, Some(0.0), 2060.0),
                (Class::AirPlay, "kitchen", Some(2000.0), 2050.0),
            ]),
        );
        read_with_sender(
            &mut adapter,
            crate::audio::outputs::DEFAULT_SENDER_LATENCY_MS,
        );
        assert_eq!(adapter.audio.airplay_sender_latency_ms(), None);
        assert!(
            adapter
                .snapshot()
                .calibrate_all
                .sheet
                .expect("results")
                .can_apply
        );

        adapter.apply_calibrate_all();
        let shown = adapter.snapshot().calibrate_all.sheet.expect("results");
        assert!(shown.applied && shown.can_undo);
        let airplay_ms = adapter
            .calibrate_all
            .sheet
            .as_ref()
            .and_then(|kept| kept.applied.as_ref())
            .and_then(|applied| applied.changes.iter().find(|c| c.target == Target::AirPlay))
            .expect("an AirPlay change")
            .new_ms;
        assert_eq!(
            adapter.audio.airplay_adjustment(),
            airplay_ms - crate::audio::outputs::DEFAULT_SENDER_LATENCY_MS,
            "against the default L_s"
        );

        let fake = FakeAirPlay::new();
        adapter.audio_mut().set_airplay(fake.link(), None);
        adapter.poll();
        assert_eq!(adapter.audio.airplay_sender_latency_ms(), Some(1750.0));
        assert_eq!(
            adapter.snapshot().airplay_delay_ms,
            Some(airplay_ms - crate::audio::outputs::DEFAULT_SENDER_LATENCY_MS + 1750.0)
        );
    }

    // covers: S238, S395
    #[test]
    fn an_airplay_delay_changed_while_no_sender_runs_keeps_the_results_and_apply_writes_nothing() {
        let base = crate::audio::outputs::DEFAULT_SENDER_LATENCY_MS;
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        keep(
            &mut adapter,
            crate::audio::calibrate_all::tests::sheet_of(&[
                (Class::Local, SPEAKERS, Some(0.0), 2010.0),
                (Class::Local, HEADPHONES, Some(0.0), 2060.0),
                (Class::AirPlay, "kitchen", Some(base), base + 50.0),
            ]),
        );
        read_with_sender(&mut adapter, base);
        adapter.poll();
        assert_eq!(adapter.audio.airplay_sender_latency_ms(), None);
        assert!(adapter.snapshot().calibrate_all.sheet.is_some());

        adapter.set_airplay_delay(120.0);
        adapter.poll();
        assert!(adapter.snapshot().calibrate_all.sheet.is_some());
        adapter.apply_calibrate_all();
        let state = adapter.snapshot().calibrate_all;
        assert!(state.sheet.is_some_and(|sheet| !sheet.applied));
        assert_eq!(
            state.phase,
            AllPhase::Stale,
            "Apply would undo the new AirPlay delay"
        );
        assert_eq!(adapter.audio.airplay_adjustment(), 120.0);
    }

    // covers: S238, S395
    #[test]
    fn an_airplay_adjustment_changed_under_the_20000_ms_clamp_refuses_apply() {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        let fake = FakeAirPlay::new();
        adapter.audio_mut().set_airplay(fake.link(), None);
        fake.set_latency(std::time::Duration::from_millis(2000));
        adapter.poll();
        adapter.audio.set_airplay_adjustment(18_500.0);
        assert_eq!(adapter.snapshot().airplay_delay_ms, Some(20_000.0));
        keep(
            &mut adapter,
            crate::audio::calibrate_all::tests::sheet_of(&[
                (Class::Local, SPEAKERS, Some(0.0), 2010.0),
                (Class::Local, HEADPHONES, Some(0.0), 2060.0),
                (Class::AirPlay, "kitchen", Some(20_000.0), 20_050.0),
            ]),
        );
        read_with_sender(&mut adapter, 2000.0);

        fake.set_latency(std::time::Duration::from_millis(1750));
        adapter.poll();
        // The user enters A = 18 150 ms; against the run's L_s it still clamps
        // to 20 000.
        adapter.set_airplay_delay(18_150.0);
        adapter.apply_calibrate_all();
        let state = adapter.snapshot().calibrate_all;
        assert!(state.sheet.is_some_and(|sheet| !sheet.applied));
        assert_eq!(
            state.phase,
            AllPhase::Stale,
            "Apply would undo the new AirPlay delay"
        );
        assert_eq!(adapter.audio.airplay_adjustment(), 18_150.0);
    }

    /// Applies an AirPlay row against a sender's L_s of 2000 ms, then a
    /// new sender, as after Retry, starts at 1750 ms.
    fn applied_before_a_new_sender() -> (AudioAdapter<MockBackend>, FakeAirPlay, f64) {
        let mut adapter = adapter();
        turn_on(&mut adapter, SPEAKERS);
        let old = FakeAirPlay::new();
        adapter.audio_mut().set_airplay(old.link(), None);
        old.set_latency(std::time::Duration::from_millis(2000));
        adapter.poll();
        assert_eq!(adapter.audio.airplay_sender_latency_ms(), Some(2000.0));
        adapter.audio.set_airplay_adjustment(100.0);
        keep(
            &mut adapter,
            crate::audio::calibrate_all::tests::sheet_of(&[
                (Class::Local, SPEAKERS, Some(0.0), 2010.0),
                (Class::Local, HEADPHONES, Some(0.0), 2060.0),
                (Class::AirPlay, "kitchen", Some(2100.0), 2150.0),
            ]),
        );
        read_with_sender(&mut adapter, 2000.0);
        adapter.apply_calibrate_all();
        let written = adapter.audio.airplay_adjustment();
        assert_ne!(written, 100.0, "Apply wrote a new adjustment");

        let new = FakeAirPlay::new();
        adapter.audio_mut().set_airplay(new.link(), None);
        adapter.poll();
        assert_eq!(adapter.audio.airplay_sender_latency_ms(), Some(1750.0));
        (adapter, new, written)
    }

    // covers: S238
    #[test]
    fn a_new_sender_latency_after_apply_keeps_undo_and_undo_restores_the_adjustment() {
        let (mut adapter, _sender, written) = applied_before_a_new_sender();
        assert!(
            adapter
                .snapshot()
                .calibrate_all
                .sheet
                .expect("results")
                .can_undo,
            "the user changed nothing, only L_s moved"
        );
        assert_eq!(adapter.audio.airplay_adjustment(), written);

        adapter.undo_calibrate_all();
        assert_eq!(adapter.audio.airplay_adjustment(), 100.0);
    }

    // covers: S238
    #[test]
    fn an_airplay_delay_changed_after_apply_still_drops_undo() {
        let (mut adapter, _sender, written) = applied_before_a_new_sender();
        let shown = adapter
            .snapshot()
            .airplay_field_ms()
            .expect("a sender runs");
        adapter.set_airplay_delay(shown + 40.0);
        adapter.poll();
        assert_ne!(adapter.audio.airplay_adjustment(), written);
        assert!(
            !adapter
                .snapshot()
                .calibrate_all
                .sheet
                .expect("results")
                .can_undo
        );
    }

    // covers: S362
    #[test]
    fn calibrate_all_says_why_it_cant_start() {
        let mut adapter = AudioAdapter::new(
            reference_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        assert_eq!(
            adapter.snapshot().calibrate_all.blocked,
            Some(Failure::NotPlaying(calibration::Missing {
                reference: !enabled(&adapter, "builtin"),
                ..calibration::Missing::STREAMING
            }))
        );
        turn_on(&mut adapter, "builtin");
        assert_eq!(
            adapter.snapshot().calibrate_all.blocked,
            Some(Failure::NothingToMeasure)
        );
        turn_on(&mut adapter, "bluetooth");
        assert_eq!(adapter.snapshot().calibrate_all.blocked, None);
        // The mock has no microphone: refused before the music fades.
        adapter.start_calibrate_all();
        let state = adapter.snapshot();
        assert_eq!(
            state.calibrate_all.phase,
            AllPhase::Failed(Failure::NoMicrophone)
        );
        assert!(!state.calibration.busy);
    }

    // covers: S362
    #[test]
    fn headphones_that_are_on_are_listed_left_out_until_included_anyway() {
        let mut audio = reference_audio();
        audio.set_output_traits(
            "bluetooth",
            crate::audio::outputs::DeviceTraits {
                form_factor: Some(3),
                enumerator: Some("BTHENUM".to_owned()),
                ..Default::default()
            },
        );
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        turn_on(&mut adapter, "builtin");
        turn_on(&mut adapter, "bluetooth");
        let state = adapter.snapshot();
        assert_eq!(state.calibrate_all.blocked, Some(Failure::OnlyLeftOut));
        assert_eq!(
            state.calibrate_all.left_out,
            vec![LeftOutRow {
                id: "bluetooth".to_owned(),
                name: "Earbuds".to_owned(),
                kind: MicKind::Headphones,
                included: false,
            }]
        );
        assert_eq!(
            speaker_of(&adapter, &speaker_key("bluetooth")).mic_left_out,
            Some(MicKind::Headphones)
        );
        assert_eq!(
            speaker_of(&adapter, &speaker_key("builtin")).mic_left_out,
            None
        );
        assert_eq!(speaker_of(&adapter, &speaker_key("tv")).mic_left_out, None);
        // Its row offers no Calibrate with Microphone, and none starts.
        adapter.start_calibration(&speaker_key("bluetooth"));
        assert_eq!(adapter.snapshot().calibration.speaker_id, None);

        adapter.include_in_calibration("bluetooth", true);
        let state = adapter.snapshot();
        assert_eq!(state.calibrate_all.blocked, None);
        assert!(state.calibrate_all.left_out[0].included);
        adapter.include_in_calibration("bluetooth", false);
        assert_eq!(
            adapter.snapshot().calibrate_all.blocked,
            Some(Failure::OnlyLeftOut)
        );
        adapter.include_in_calibration("bluetooth", true);
        adapter.close_calibrate_all();
        assert!(
            !adapter.snapshot().calibrate_all.left_out[0].included,
            "Include Anyway lasts until the results close"
        );
    }

    fn reference_audio() -> MockBackend {
        let mut audio = MockBackend::empty();
        audio.connect_output_as("builtin", "Speakers", OutputKind::BuiltIn);
        audio.connect_output_as("bluetooth", "Earbuds", OutputKind::Bluetooth);
        audio.connect_output_as("tv", "TV", OutputKind::Hdmi);
        audio
    }

    // covers: S228
    #[test]
    fn the_sync_hint_names_a_renamed_reference_by_its_new_name() {
        let mut adapter = AudioAdapter::new(
            reference_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        adapter.poll();
        adapter.rename_speaker(&key("builtin"), "Desk");
        assert_eq!(adapter.snapshot().reference_name.as_deref(), Some("Desk"));
    }

    // covers: S180
    #[test]
    fn an_older_settings_file_is_migrated_once_and_saved_in_the_new_version() {
        let dir = test_dir("adapter-settings-delay-migration");
        let path = dir.join(settings::FILE_NAME);
        std::fs::write(
            &path,
            r#"{
                "version": 1,
                "outputs": {
                    "builtin": {"enabled": true, "delay_ms": 250},
                    "bluetooth": {"enabled": true, "delay_ms": 0},
                    "tv": {"delay_ms": 120}
                }
            }"#,
        )
        .expect("written");
        let adapter = launch(reference_audio(), &path);
        let state = adapter.snapshot();
        assert_eq!(state.reference_name.as_deref(), Some("Speakers"));
        assert_eq!(speaker_of(&adapter, &key("builtin")).delay_ms, None);
        assert_eq!(
            speaker_of(&adapter, &key("bluetooth")).delay_ms,
            Some(-250.0)
        );
        assert_eq!(speaker_of(&adapter, &key("tv")).delay_ms, Some(-130.0));
        assert_eq!(adapter.audio.airplay_adjustment(), 250.0);
        let (saved, found) = SettingsFile::at(path.clone()).load();
        assert_eq!(
            found,
            settings::Loaded::Read {
                version: settings::VERSION,
                adjusted: false,
                unreadable: Vec::new(),
                dropped: Vec::new(),
            }
        );
        assert_eq!(settings::VERSION, 3);
        assert_eq!(saved.outputs["bluetooth"].delay_ms, -250.0);
        assert_eq!(saved.outputs["tv"].delay_ms, -130.0);
        assert_eq!(saved.outputs["builtin"].delay_ms, 0.0);
        assert!(saved.outputs["builtin"].enabled);
        assert_eq!(saved.airplay_adjustment_ms, 250.0);

        // The next launch reads the new format and migrates nothing again.
        let adapter = launch(reference_audio(), &path);
        assert_eq!(
            speaker_of(&adapter, &key("bluetooth")).delay_ms,
            Some(-250.0)
        );
        assert_eq!(adapter.audio.airplay_adjustment(), 250.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S180
    #[test]
    fn auto_connect_at_the_first_launch_after_the_upgrade_starts_at_the_migrated_delays() {
        let dir = test_dir("adapter-settings-delay-migration-auto-connect");
        let path = dir.join(settings::FILE_NAME);
        std::fs::write(
            &path,
            r#"{
                "version": 1,
                "outputs": {
                    "builtin": {"enabled": true, "delay_ms": 250},
                    "bluetooth": {"enabled": true, "delay_ms": 0}
                },
                "auto_connect": ["lc:bluetooth"]
            }"#,
        )
        .expect("written");
        let log = DebugLog::new(Some(dir.join(FILE_NAME)));
        let mut audio = reference_audio();
        audio.set_debug_log(log.clone());
        let file = SettingsFile::at(path.clone());
        let adapter = AudioAdapter::with_settings(audio, || "09.41".to_owned(), log.clone(), file);
        assert!(
            adapter.snapshot().running,
            "the auto-connect speaker starts"
        );
        assert_eq!(local_delay(&adapter, "builtin"), 12_000, "250 ms at 48 kHz");
        assert_eq!(local_delay(&adapter, "bluetooth"), 0);
        assert!(log.flush(TEST_FLUSH));
        let messages = read_messages(&dir.join(FILE_NAME));
        assert!(
            !messages.iter().any(|message| message.contains("delay now")),
            "the outputs start at their migrated hold-backs, not re-timed: {messages:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A Linux card's own sinks, which ALSA names after what they play on.
    const CARD_SPEAKER: &str = "alsa_output.pci-0000_00_1f.3.HiFi__Speaker__sink";
    const CARD_JACK: &str = "alsa_output.pci-0000_00_1f.3.HiFi__Headphones__sink";

    /// A launch with `listed` connected, from settings 0.9.4 saved: the card's
    /// speaker at `tuned` ms, a Bluetooth speaker at −150 ms and the TV, hidden,
    /// at 40 ms, around the jack at 0.
    fn launch_tuned(
        folder: &str,
        tuned: f64,
        listed: &[&str],
    ) -> (AudioAdapter<MockBackend>, PathBuf) {
        let path = test_dir(folder).join(settings::FILE_NAME);
        let file = format!(
            r#"{{"version": 3, "airplay_adjustment_ms": 50, "outputs": {{
                "{CARD_JACK}": {{"delay_ms": 0}}, "{CARD_SPEAKER}": {{"delay_ms": {tuned}}},
                "bluetooth": {{"delay_ms": -150}}, "tv": {{"delay_ms": 40}}}},
                "hidden_speakers": [{{"key": "{}", "name": "TV", "kind": "HDMI"}}]}}"#,
            key("tv")
        );
        std::fs::write(&path, file).expect("written");
        (launch(tuned_audio(listed), &path), path)
    }

    fn tuned_audio(listed: &[&str]) -> MockBackend {
        let mut audio = MockBackend::empty();
        for id in listed {
            connect_tuned(&mut audio, id);
        }
        audio
    }

    fn connect_tuned(audio: &mut MockBackend, id: &str) {
        let kind = match id {
            "bluetooth" => OutputKind::Bluetooth,
            "tv" => OutputKind::Hdmi,
            _ => OutputKind::BuiltIn,
        };
        audio.connect_output_as(id, id, kind);
    }

    /// The delay each listed output's row shows, `None` for the reference.
    fn shown_delays(adapter: &AudioAdapter<MockBackend>, ids: &[&str]) -> Vec<Option<f64>> {
        ids.iter()
            .map(|id| speaker_of(adapter, &key(id)).delay_ms)
            .collect()
    }

    const TUNED: [&str; 3] = [CARD_JACK, CARD_SPEAKER, "bluetooth"];

    // covers: S174
    #[test]
    fn a_delay_saved_on_the_speaker_in_0_9_4_stays_and_so_does_the_file() {
        for tuned in [200.0, -200.0] {
            let all = [CARD_JACK, CARD_SPEAKER, "bluetooth", "tv"];
            let (mut adapter, path) = launch_tuned("adapter-reference-tuned", tuned, &all);
            assert_eq!(
                shown_delays(&adapter, &TUNED),
                [None, Some(tuned), Some(-150.0)]
            );
            adapter.unhide_speaker(&key("tv"));
            assert_eq!(speaker_of(&adapter, &key("tv")).delay_ms, Some(40.0));
            // Nothing moved for 0.9.4 to find if the user goes back to it.
            adapter.save_settings();
            let (saved, _) = SettingsFile::at(path).load();
            // An output at the defaults has no entry.
            let delays = all.map(|id| saved.outputs.get(id).map_or(0.0, |output| output.delay_ms));
            assert_eq!(delays, [0.0, tuned, -150.0, 40.0]);
            assert_eq!(saved.airplay_adjustment_ms, 50.0);
        }
    }

    // covers: S174, S181
    #[test]
    fn the_speakers_delay_field_stays_while_its_user_moves_it_through_0() {
        let (mut adapter, path) = launch_tuned("adapter-reference-dragged", 200.0, &TUNED);
        for (step, ms) in [150.0, 0.0, -50.0, 0.0].into_iter().enumerate() {
            adapter.set_speaker_delay(&key(CARD_SPEAKER), ms);
            // A device that comes or goes picks the reference again.
            connect_tuned(adapter.audio_mut(), "tv");
            if step % 2 == 1 {
                adapter.audio_mut().disconnect_output("tv");
            }
            adapter.poll();
            assert_eq!(
                shown_delays(&adapter, &TUNED),
                [None, Some(ms), Some(-150.0)]
            );
        }
        // Saved at 0, it is the reference from the next launch on.
        adapter.save_settings();
        drop(adapter);
        let adapter = launch(tuned_audio(&TUNED), &path);
        assert_eq!(
            shown_delays(&adapter, &TUNED),
            [Some(0.0), None, Some(-150.0)]
        );
    }

    // covers: S174, S181
    #[test]
    fn a_delay_typed_in_0_9_4_for_a_card_without_a_form_factor_stays_in_its_row() {
        use crate::audio::pipewire::graph::{Node, sink_kind, sink_traits};
        let (adapter, path) = launch_tuned("adapter-own-output-tuned", 120.0, &["bluetooth"]);
        drop(adapter);
        let launched = || {
            let mut audio = tuned_audio(&["bluetooth"]);
            for name in [CARD_JACK, CARD_SPEAKER] {
                let mut node = Node {
                    described: true,
                    ..Node::default()
                };
                for (key, value) in [("node.name", name), ("device.id", "42")] {
                    node.props.insert(key.to_owned(), value.to_owned());
                }
                audio.connect_output_as(name, name, sink_kind(&node));
                audio.set_output_traits(name, sink_traits(&node));
            }
            launch(audio, &path)
        };
        let mut adapter = launched();
        assert_eq!(
            shown_delays(&adapter, &TUNED),
            [Some(0.0), Some(120.0), Some(-150.0)]
        );
        // Saved at 0, it is the reference from the next launch on.
        adapter.set_speaker_delay(&key(CARD_SPEAKER), 0.0);
        adapter.save_settings();
        drop(adapter);
        assert_eq!(
            shown_delays(&launched(), &TUNED),
            [Some(0.0), None, Some(-150.0)]
        );
    }

    // covers: S174
    #[test]
    fn an_output_unplugged_at_the_launch_comes_back_to_the_same_reference() {
        for away in [CARD_SPEAKER, CARD_JACK] {
            let there: Vec<&str> = TUNED.into_iter().filter(|id| *id != away).collect();
            let (mut adapter, _) = launch_tuned("adapter-reference-replugged", 200.0, &there);
            for _ in 0..2 {
                connect_tuned(adapter.audio_mut(), away);
                adapter.poll();
                assert_eq!(
                    shown_delays(&adapter, &TUNED),
                    [None, Some(200.0), Some(-150.0)]
                );
                adapter.audio_mut().disconnect_output(away);
                adapter.poll();
            }
        }
    }

    // covers: S180
    #[test]
    fn a_stored_airplay_speaker_delay_never_reaches_the_sender() {
        let dir = test_dir("adapter-settings-airplay-speaker-delay");
        let path = dir.join(settings::FILE_NAME);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let id = id_of(&kitchen);
        std::fs::write(
            &path,
            format!(
                r#"{{"version": 1, "airplay": {{"{id}": {{"enabled": true, "delay_ms": 300}}}}}}"#
            ),
        )
        .expect("written");
        let mut audio = launch_audio();
        let fake = FakeAirPlay::new();
        audio.set_airplay(fake.link(), None);
        fake.appear(&kitchen);
        let mut adapter = launch(audio, &path);
        adapter.poll();
        turn_on(&mut adapter, SPEAKERS);
        adapter.poll();
        let delays: Vec<_> = fake
            .take_calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Add {
                    id: added, delay, ..
                } if added == id => Some(delay),
                Call::Delay(speaker, delay) if speaker == id => Some(delay),
                _ => None,
            })
            .collect();
        assert!(!delays.is_empty(), "Kitchen joins the stream");
        assert!(delays.iter().all(|delay| delay.is_zero()), "{delays:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S180
    #[test]
    fn an_older_file_waits_for_an_output_list_before_it_is_migrated() {
        let dir = test_dir("adapter-settings-delay-migration-wait");
        let path = dir.join(settings::FILE_NAME);
        std::fs::write(
            &path,
            r#"{"version": 1, "outputs": {"builtin": {"delay_ms": 250}, "tv": {"delay_ms": 120}}}"#,
        )
        .expect("written");
        let mut audio = reference_audio();
        audio.fail_listing(Some(BackendError::System {
            call: "IMMDeviceEnumerator::EnumAudioEndpoints",
            code: -1,
        }));
        let mut adapter = launch(audio, &path);
        adapter.poll();
        let (saved, found) = SettingsFile::at(path.clone()).load();
        assert!(
            matches!(found, settings::Loaded::Read { version: 1, .. }),
            "not saved before the migration: {found}"
        );
        assert_eq!(saved.outputs["tv"].delay_ms, 120.0);
        adapter.audio_mut().fail_listing(None);
        adapter.poll();
        assert_eq!(speaker_of(&adapter, &key("tv")).delay_ms, Some(-130.0));
        let (saved, _) = SettingsFile::at(path.clone()).load();
        assert_eq!(saved.outputs["tv"].delay_ms, -130.0);
        assert_eq!(saved.airplay_adjustment_ms, 250.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S178, S181
    #[test]
    fn the_airplay_delay_field_shows_only_the_extra_delay_and_an_upgrade_keeps_what_plays() {
        let (mut with_sender, fake, kitchen, _) = airplay_adapter();
        let field = |adapter: &AudioAdapter<MockBackend>| {
            let state = adapter.snapshot();
            let speaker = state
                .speakers
                .iter()
                .find(|speaker| speaker.id == ap(&kitchen))
                .expect("listed");
            crate::remote::delay_field(&state, speaker)
        };
        // An extra delay of 78 ms stored by an earlier version, which showed
        // it as 278 against a sender latency of 200 ms.
        with_sender.audio.set_airplay_adjustment(78.0);
        fake.set_latency(std::time::Duration::from_millis(200));
        with_sender.poll();
        assert_eq!(field(&with_sender), Some((78.0, -2000, 20_000)));
        assert_eq!(with_sender.airplay_delay_ms(), Some(278.0), "what plays");
        // The automatic part steps from 200 to 300 ms on its own.
        fake.set_latency(std::time::Duration::from_millis(300));
        with_sender.poll();
        assert_eq!(field(&with_sender), Some((78.0, -2000, 20_000)));
        assert_eq!(with_sender.airplay_delay_ms(), Some(378.0));
        with_sender.set_airplay_delay(120.0);
        assert_eq!(with_sender.audio.airplay_adjustment(), 120.0);
        assert_eq!(field(&with_sender).map(|(ms, _, _)| ms), Some(120.0));
        assert_eq!(with_sender.airplay_delay_ms(), Some(420.0));
        with_sender.set_airplay_delay(f64::NAN);
        assert_eq!(with_sender.audio.airplay_adjustment(), 120.0);
        with_sender.set_airplay_delay(-2500.0);
        assert_eq!(with_sender.audio.airplay_adjustment(), -2000.0, "clamped");
        // Without an AirPlay sender there is no field.
        assert_eq!(adapter().snapshot().airplay_delay_ms, None);
    }

    // covers: S383
    #[test]
    fn an_auto_connect_speaker_that_is_there_at_launch_starts_streaming() {
        let dir = test_dir("adapter-settings-auto-connect");
        let path = dir.join(settings::FILE_NAME);
        let mut adapter = launch(launch_audio(), &path);
        adapter.set_auto_connect(&key(HEADPHONES), true);
        adapter.save_settings();

        let adapter = launch(launch_audio(), &path);
        assert!(adapter.snapshot().running);
        assert_eq!(playing(&adapter), [HEADPHONES]);

        // Not there at launch: nothing starts until it is plugged in.
        let mut audio = launch_audio();
        audio.disconnect_output(HEADPHONES);
        let mut adapter = launch(audio, &path);
        assert!(!adapter.snapshot().running);
        adapter.audio_mut().connect_output(HEADPHONES, "Headphones");
        adapter.poll();
        assert_eq!(playing(&adapter), [HEADPHONES]);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S170 (the launch that skips auto-connect)
    #[test]
    fn a_debug_launch_without_auto_connect_lists_every_speaker_and_switches_none_on() {
        use crate::debug_log::skips_auto_connect;
        use std::ffi::OsStr;
        let one = Some(OsStr::new("1"));
        assert!(skips_auto_connect(one, one));
        assert!(
            !skips_auto_connect(None, one),
            "ignored without the debug log"
        );
        assert!(!skips_auto_connect(Some(OsStr::new("0")), one));
        assert!(!skips_auto_connect(one, None));
        assert!(!skips_auto_connect(one, Some(OsStr::new("true"))));

        let dir = test_dir("adapter-settings-no-auto-connect");
        let path = dir.join(settings::FILE_NAME);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        // Each launch has its own sender, which finds Kitchen.
        let audio = || {
            let fake = FakeAirPlay::new();
            let mut audio = launch_audio();
            audio.set_airplay(fake.link(), None);
            fake.appear(&kitchen);
            audio
        };
        let mut adapter = launch(audio(), &path);
        adapter.poll();
        adapter.set_auto_connect(&key(HEADPHONES), true);
        adapter.set_auto_connect(&ap(&kitchen), true);
        adapter.save_settings();

        let file = SettingsFile::at(path.clone());
        let mut adapter = AudioAdapter::launched(
            audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
            file.load(),
            file,
            Some(crate::debug_log::NO_AUTO_CONNECT_VAR),
        );
        adapter.poll();
        adapter.poll();
        let state = adapter.snapshot();
        assert!(!state.running);
        let headphones = state.speaker(&key(HEADPHONES)).expect("listed");
        let kitchen_row = state.speaker(&ap(&kitchen)).expect("listed");
        assert!(!headphones.enabled && headphones.auto_connect);
        assert!(!kitchen_row.enabled && kitchen_row.auto_connect);
        assert!(adapter.audio.enabled_airplay().is_empty());
        assert!(adapter.audio.enabled_outputs().is_empty());

        // Appearing later doesn't switch it on either.
        adapter.audio_mut().disconnect_output(HEADPHONES);
        adapter.poll();
        adapter.audio_mut().connect_output(HEADPHONES, "Headphones");
        adapter.poll();
        assert!(!adapter.snapshot().running);

        // A click still works, and the marks are saved as they were.
        adapter.set_speaker_enabled(&key(SPEAKERS), true);
        assert_eq!(playing(&adapter), [SPEAKERS]);
        adapter.save_settings();
        drop(adapter);
        let mut adapter = launch(audio(), &path);
        adapter.poll();
        assert!(adapter.snapshot().running, "the next launch auto-connects");
        assert!(playing(&adapter).contains(&HEADPHONES.to_owned()));
        assert!(adapter.snapshot().speaker(&ap(&kitchen)).unwrap().enabled);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S170 (the launch that skips auto-connect)
    #[test]
    fn a_debug_launch_without_auto_connect_holds_the_speakers_on_off_and_saves_nothing() {
        let dir = test_dir("adapter-settings-no-auto-connect-held");
        let path = dir.join(settings::FILE_NAME);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let audio = || {
            let fake = FakeAirPlay::new();
            let mut audio = launch_audio();
            audio.set_airplay(fake.link(), None);
            fake.appear(&kitchen);
            audio
        };
        let mut adapter = launch(audio(), &path);
        adapter.poll();
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        adapter.set_auto_connect(&key(HEADPHONES), true);
        adapter.save_settings();
        drop(adapter);
        let before = std::fs::read(&path).expect("saved");

        let file = SettingsFile::at(path.clone());
        let mut adapter = AudioAdapter::launched(
            audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
            file.load(),
            file,
            Some(crate::debug_log::NO_AUTO_CONNECT_VAR),
        );
        adapter.poll();
        adapter.poll();
        let state = adapter.snapshot();
        assert!(!state.running);
        for id in [key(SPEAKERS), key(HEADPHONES), ap(&kitchen)] {
            assert!(
                !state.speaker(&id).expect("listed").enabled,
                "{id} held off"
            );
        }
        assert!(adapter.audio.enabled_outputs().is_empty());
        assert!(adapter.audio.enabled_airplay().is_empty());

        // A click plays, and nothing of the run reaches the file.
        adapter.set_speaker_enabled(&key(HEADPHONES), true);
        assert_eq!(playing(&adapter), [HEADPHONES]);
        adapter.set_auto_connect(&key(HEADPHONES), false);
        adapter.set_speaker_volume(&key(HEADPHONES), 12.0);
        adapter.poll();
        adapter.save_settings();
        drop(adapter);
        assert_eq!(std::fs::read(&path).expect("still there"), before);

        let mut adapter = launch(audio(), &path);
        adapter.poll();
        let state = adapter.snapshot();
        assert!(state.speaker(&key(SPEAKERS)).unwrap().enabled);
        assert!(state.speaker(&ap(&kitchen)).unwrap().enabled);
        assert!(state.speaker(&key(HEADPHONES)).unwrap().auto_connect);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_preview_play_switch_turns_its_output_on_for_the_run_only() {
        let dir = test_dir("adapter-settings-preview-play");
        let path = dir.join(settings::FILE_NAME);
        let mut adapter = launch(launch_audio(), &path);
        adapter.poll();
        adapter.set_speaker_volume(&key(SPEAKERS), 30.0);
        adapter.save_settings();
        drop(adapter);
        let before = std::fs::read(&path).expect("saved");

        // As `os::engine::backend` launches it for AUDIOSYNC_PREVIEW_PLAY,
        // and as `main::run` then switches the output on.
        let file = SettingsFile::at(path.clone());
        let mut adapter = AudioAdapter::launched(
            launch_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
            file.load(),
            file,
            Some(crate::PREVIEW_PLAY_VAR),
        );
        adapter.poll();
        adapter.set_speaker_enabled(&key(SPEAKERS), true);
        assert_eq!(playing(&adapter), [SPEAKERS]);
        adapter.poll();
        adapter.save_settings();
        drop(adapter);
        assert_eq!(std::fs::read(&path).expect("still there"), before);

        let mut adapter = launch(launch_audio(), &path);
        adapter.poll();
        assert!(!adapter.snapshot().speaker(&key(SPEAKERS)).unwrap().enabled);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S384
    #[test]
    fn a_device_missing_at_launch_keeps_its_settings_until_it_is_back() {
        let dir = test_dir("adapter-settings-missing");
        let path = dir.join(settings::FILE_NAME);
        let mut adapter = launch(launch_audio(), &path);
        turn_on(&mut adapter, HEADPHONES);
        adapter.set_speaker_delay(&key(HEADPHONES), 120.0);
        adapter.set_speaker_volume(&key(HEADPHONES), 25.0);
        adapter.set_running(false);
        adapter.poll();

        let mut audio = launch_audio();
        audio.disconnect_output(HEADPHONES);
        let mut adapter = launch(audio, &path);
        assert!(adapter.snapshot().speaker(&key(HEADPHONES)).is_none());
        // Other changes are saved; the missing device's settings stay.
        adapter.set_speaker_volume(&key(SPEAKERS), 80.0);
        adapter.poll();
        let (saved, _) = SettingsFile::at(path.clone()).load();
        assert_eq!(
            saved.outputs.get(HEADPHONES),
            Some(&SavedSpeaker {
                enabled: true,
                volume: 25.0,
                delay_ms: 120.0,
            })
        );
        assert_eq!(saved.outputs[SPEAKERS].volume, 80.0);

        adapter.audio_mut().connect_output(HEADPHONES, "Headphones");
        adapter.poll();
        let headphones = speaker_of(&adapter, &key(HEADPHONES));
        assert!(headphones.enabled);
        assert_eq!(headphones.volume, 25.0);
        assert_eq!(headphones.delay_ms, Some(120.0));
        assert!(
            !adapter.snapshot().running,
            "it isn't an auto-connect speaker"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S252, S290
    #[test]
    fn an_airplay_row_shows_the_device_level_and_a_preset_keeps_the_own_volume() {
        let path = test_dir("adapter-airplay-device-level").join(settings::FILE_NAME);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let fake = FakeAirPlay::new();
        fake.appear(&kitchen);
        let mut audio = launch_audio();
        audio.set_airplay(fake.link(), None);
        let mut adapter = launch(audio, &path);
        adapter.poll();
        let id = ap(&kitchen);
        adapter.set_speaker_enabled(&id, true);
        adapter.set_master_volume(63.0);
        adapter.set_speaker_volume(&id, 20.0);
        let row = |adapter: &AudioAdapter<MockBackend>| {
            let speaker = speaker_of(adapter, &id);
            let nearest = |value: f64| (value * 1e6).round() / 1e6;
            (nearest(speaker.volume), speaker.own_volume.map(nearest))
        };
        assert_eq!(row(&adapter), (20.0, Some(20.0)), "the master leaves both");
        let preset = adapter
            .capture_preset("preset:1", "Evening")
            .expect("a speaker is on");
        let member = preset
            .members
            .iter()
            .find(|member| member.key == id)
            .expect("stored");
        assert_eq!(
            member.volume.map(|volume| (volume * 1e6).round() / 1e6),
            Some(20.0),
            "the own volume"
        );

        adapter.set_master_volume(100.0);
        adapter.set_speaker_volume(&id, 80.0);
        assert_eq!(row(&adapter), (80.0, Some(80.0)));
        adapter.presets = vec![preset];
        adapter
            .recall_preset("preset:1")
            .expect("the preset exists");
        assert_eq!(row(&adapter), (20.0, Some(20.0)));
        assert_eq!(adapter.current_preset().as_deref(), Some("preset:1"));
    }

    // covers: S212
    #[test]
    fn airplay_speakers_get_their_settings_back_when_found() {
        let dir = test_dir("adapter-settings-airplay");
        let path = dir.join(settings::FILE_NAME);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let with_airplay = |fake: &FakeAirPlay| {
            let mut audio = launch_audio();
            audio.set_airplay(fake.link(), None);
            audio
        };
        let fake = FakeAirPlay::new();
        fake.appear(&kitchen);
        let mut adapter = launch(with_airplay(&fake), &path);
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        adapter.set_speaker_volume(&ap(&kitchen), 30.0);
        adapter.set_running(false);
        adapter.poll();

        // Found only after the launch, as discovery does.
        let fake = FakeAirPlay::new();
        let mut adapter = launch(with_airplay(&fake), &path);
        assert!(adapter.snapshot().speaker(&ap(&kitchen)).is_none());
        fake.appear(&kitchen);
        adapter.poll();
        let speaker = speaker_of(&adapter, &ap(&kitchen));
        assert!(speaker.enabled);
        assert_eq!(speaker.volume, 30.0);

        // Without an AirPlay sender the speaker stays off, and its settings
        // stay saved for a launch that has one.
        let mut adapter = launch(launch_audio(), &path);
        adapter.set_master_volume(50.0);
        adapter.poll();
        let (saved, _) = SettingsFile::at(path.clone()).load();
        assert_eq!(saved.master_volume, 50.0);
        assert_eq!(
            saved.airplay.get(&id_of(&kitchen)),
            Some(&SavedSpeaker {
                enabled: true,
                volume: 30.0,
                delay_ms: 0.0,
            })
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S385
    #[test]
    fn a_bad_settings_file_is_logged_and_ignored_then_replaced() {
        let dir = test_dir("adapter-settings-log");
        let path = dir.join(settings::FILE_NAME);
        std::fs::write(&path, "{\"version\": 1, \"outputs\": ").expect("written");
        let log = DebugLog::new(Some(dir.join(FILE_NAME)));
        let file = SettingsFile::at(path.clone());
        let mut adapter =
            AudioAdapter::with_settings(launch_audio(), || "09.41".to_owned(), log.clone(), file);
        assert!(!adapter.snapshot().running);
        assert_eq!(
            speaker_of(&adapter, &key(SPEAKERS)).volume,
            DEFAULT_LOCAL_POSITION
        );
        adapter.poll();
        assert!(
            std::fs::read_to_string(&path)
                .expect("still there")
                .ends_with(": "),
            "an ignored file is left alone until something changes"
        );
        adapter.set_master_volume(64.0);
        adapter.poll();
        assert_eq!(SettingsFile::at(path.clone()).load().0.master_volume, 64.0);

        let file = SettingsFile::at(path.clone());
        let _adapter =
            AudioAdapter::with_settings(launch_audio(), || "09.41".to_owned(), log.clone(), file);
        assert!(log.flush(TEST_FLUSH));
        assert_in_order(
            &read_messages(&dir.join(FILE_NAME)),
            &[
                "settings: ignored: it isn't valid (",
                "settings: saved",
                "settings: read (format version 3)",
            ],
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S212
    #[test]
    fn a_settings_field_that_does_not_read_is_logged_by_name_never_by_value() {
        let launch_with = |name: &str, contents: &str| {
            let dir = test_dir(name);
            let path = dir.join(settings::FILE_NAME);
            std::fs::write(&path, contents).expect("written");
            let log = DebugLog::new(Some(dir.join(FILE_NAME)));
            let file = SettingsFile::at(path);
            let _adapter = AudioAdapter::with_settings(
                launch_audio(),
                || "09.41".to_owned(),
                log.clone(),
                file,
            );
            assert!(log.flush(TEST_FLUSH));
            let messages = read_messages(&dir.join(FILE_NAME));
            let _ = std::fs::remove_dir_all(dir);
            messages
        };
        let messages = launch_with(
            "adapter-settings-unreadable",
            r#"{"version": 3, "master_volume": "loud-9731"}"#,
        );
        assert_in_order(
            &messages,
            &[
                "settings: read (format version 3",
                "settings: field master_volume unreadable, using default",
            ],
        );
        assert!(!messages.iter().any(|m| m.contains("loud-9731")));

        let dropped = launch_with(
            "adapter-settings-dropped",
            r#"{"version": 3, "speaker_zones": [{"id": "zone-1", "name": "Den-9731"}, 7],
                "outputs": {"out-1": {"volume": 50}, "out-2": "x"},
                "cast_addresses": ["speaker.local", 5]}"#,
        );
        assert_in_order(
            &dropped,
            &[
                "settings: read (format version 3; values out of range clamped, unusable \
                 entries dropped)",
                "settings: entry outputs[1] unreadable, dropped",
                "settings: entry speaker_zones[1] unreadable, dropped",
                "settings: entry cast_addresses[1] unreadable, dropped",
            ],
        );
        assert!(!dropped.iter().any(|m| m.contains("9731")));

        let unnamed = launch_with(
            "adapter-settings-dropped-preset",
            r#"{"version": 3, "speaker_presets_migrated": true,
                "speaker_presets": [{"id": "p1", "gains_db": [0, 0, 0, 0, 0, 0, 0, 0, 0, 0]}]}"#,
        );
        assert_in_order(
            &unnamed,
            &[
                "settings: read (format version 3; values out of range clamped, unusable \
                 entries dropped)",
                "settings: entry speaker_presets[0] unreadable, dropped",
            ],
        );

        let clean = launch_with(
            "adapter-settings-clean",
            &settings::Settings::default().to_json(),
        );
        assert!(clean.iter().any(|m| m.starts_with("settings: read")));
        assert!(!clean.iter().any(|m| m.contains("unreadable")), "{clean:?}");
    }

    // covers: S385
    #[test]
    fn a_newer_settings_file_is_kept_aside_once_and_logged() {
        let dir = test_dir("adapter-settings-newer");
        let path = dir.join(settings::FILE_NAME);
        let newer = format!("{{\"version\": {}}}", settings::VERSION + 1);
        std::fs::write(&path, &newer).expect("written");
        let log = DebugLog::new(Some(dir.join(FILE_NAME)));
        let file = SettingsFile::at(path.clone());
        let mut adapter =
            AudioAdapter::with_settings(launch_audio(), || "09.41".to_owned(), log.clone(), file);
        adapter.set_master_volume(64.0);
        adapter.poll();
        adapter.set_master_volume(65.0);
        adapter.poll();
        assert_eq!(
            crate::data_folder::copies_kept_aside(&dir, "settings.newer"),
            [newer.into_bytes()]
        );
        assert!(log.flush(TEST_FLUSH));
        let messages = read_messages(&dir.join(FILE_NAME));
        assert_in_order(
            &messages,
            &[
                "settings: ignored: a newer AudioSync wrote it",
                "settings: a newer AudioSync's file was kept as settings.newer-",
                "settings: saved",
                "settings: saved",
            ],
        );
        let kept_lines = messages
            .iter()
            .filter(|message| message.contains("was kept as"))
            .count();
        assert_eq!(kept_lines, 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S393
    #[test]
    fn an_airplay_speaker_on_while_windows_has_no_output_gets_a_notice() {
        let (mut adapter, _fake, kitchen, _) = airplay_adapter();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "Windows has outputs");
        adapter.audio_mut().disconnect_output(SPEAKERS);
        adapter.audio_mut().disconnect_output(HEADPHONES);
        assert!(adapter.poll());
        assert_eq!(messages(&adapter), [NoticeMessage::NoSoundOutput]);
        // Dismissed, it stays away while nothing changes.
        adapter.dismiss_all_notices();
        adapter.poll();
        assert!(messages(&adapter).is_empty());
        // An output back clears it; all gone again, it comes back.
        adapter.audio_mut().connect_output(SPEAKERS, "Speakers");
        adapter.poll();
        adapter.audio_mut().disconnect_output(SPEAKERS);
        adapter.poll();
        assert_eq!(messages(&adapter), [NoticeMessage::NoSoundOutput]);
        // With the AirPlay speaker off there's nothing to tell.
        adapter.set_speaker_enabled(&ap(&kitchen), false);
        adapter.poll();
        assert!(messages(&adapter).is_empty());
    }

    // covers: S393
    #[test]
    fn a_cast_speaker_on_while_windows_has_no_output_gets_a_notice() {
        let (mut adapter, fake) = cast_adapter();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "Windows has outputs");
        adapter.audio_mut().disconnect_output(SPEAKERS);
        adapter.audio_mut().disconnect_output(HEADPHONES);
        assert!(adapter.poll());
        assert_eq!(messages(&adapter), [NoticeMessage::NoSoundOutput]);
        adapter.dismiss_all_notices();
        adapter.poll();
        assert!(messages(&adapter).is_empty());
        adapter.audio_mut().connect_output(SPEAKERS, "Speakers");
        adapter.poll();
        adapter.audio_mut().disconnect_output(SPEAKERS);
        adapter.poll();
        assert_eq!(messages(&adapter), [NoticeMessage::NoSoundOutput]);
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), false);
        adapter.poll();
        assert!(messages(&adapter).is_empty());
        // A Cast speaker that can't play is off, so it stops counting.
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        // The stopped capture ran on while the Cast tap faded (S189).
        std::thread::sleep(crate::audio::controller::FEED_FADE);
        adapter.poll();
        assert_eq!(messages(&adapter), [NoticeMessage::NoSoundOutput]);
        fake.report(cast_ended(
            2,
            SessionEnd::Failed(CastSessionError::Connect(ConnectError::NoAddress)),
        ));
        adapter.poll();
        assert_eq!(
            messages(&adapter),
            [cast_cant_play("Kitchen", UiCastProblem::NotResponding)]
        );
    }

    /// The adapter over a settings file on a disk held busy, waiting for its
    /// saves as the app does.
    fn on_a_busy_disk(name: &str) -> (AudioAdapter<MockBackend>, HeldFile, std::path::PathBuf) {
        let path = test_dir(name).join(settings::FILE_NAME);
        let mut adapter = launch(launch_audio(), &path);
        adapter.poll();
        adapter.wait_for_saves_as_the_app();
        let disk = hold(&path);
        (adapter, disk, path)
    }

    fn saved_volume(path: &std::path::Path) -> Option<f64> {
        let (saved, _) = SettingsFile::at(path.to_path_buf()).load();
        saved.outputs.get(SPEAKERS).map(|speaker| speaker.volume)
    }

    /// Polls until `done` holds, or for a minute.
    fn poll_until(
        adapter: &mut AudioAdapter<MockBackend>,
        done: impl Fn(&AudioAdapter<MockBackend>) -> bool,
    ) {
        let until = Instant::now() + Duration::from_secs(60);
        while !done(adapter) && Instant::now() < until {
            adapter.poll();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    // covers: S385
    #[test]
    fn changes_during_a_slow_save_are_saved_after_it_and_a_quit_saves_the_last_one() {
        let (mut adapter, disk, path) = on_a_busy_disk("adapter-settings-slow-disk");
        for volume in [20.0, 30.0, 40.0] {
            adapter.set_speaker_volume(&key(SPEAKERS), volume);
            adapter.poll();
        }
        assert!(disk.is_busy(), "no poll waited for the disk");
        disk.let_go();
        poll_until(&mut adapter, |_| saved_volume(&path) == Some(40.0));
        let mut written: Vec<Option<f64>> = (disk.writes().iter())
            .map(|bytes| {
                let file: serde_json::Value = serde_json::from_slice(bytes).expect("settings");
                file["outputs"][SPEAKERS]["volume"].as_f64()
            })
            .collect();
        written.dedup();
        assert_eq!(
            written,
            [Some(20.0), Some(40.0)],
            "in order, and the last state wins"
        );

        let disk = hold(&path);
        adapter.set_speaker_volume(&key(SPEAKERS), 50.0);
        adapter.poll();
        adapter.set_speaker_volume(&key(SPEAKERS), 70.0);
        assert!(disk.is_busy(), "50 is still being saved");
        disk.let_go();
        adapter.save_settings();
        adapter.shut_down();
        assert_eq!(saved_volume(&path), Some(70.0));
    }

    // covers: S351
    #[test]
    fn a_quit_stops_waiting_for_a_disk_that_never_ends_a_save() {
        let (mut adapter, disk, _) = on_a_busy_disk("adapter-settings-stuck-disk");
        adapter.quit_wait = Duration::from_millis(200);
        adapter.set_speaker_volume(&key(SPEAKERS), 20.0);
        assert!(!adapter.save_settings(), "the change isn't on the disk");
        adapter.shut_down();
        assert!(disk.is_busy(), "the quit is over before the save is");
        disk.let_go();
    }

    // covers: S351, S385
    #[test]
    fn a_save_that_fails_during_the_quit_is_tried_once_more() {
        let (mut adapter, disk, path) = on_a_busy_disk("adapter-settings-quit-retry");
        disk.fail_once();
        adapter.set_speaker_volume(&key(SPEAKERS), 20.0);
        adapter.poll();
        disk.let_go();
        adapter.save_settings();
        adapter.shut_down();
        assert_eq!(saved_volume(&path), Some(20.0));
    }

    // covers: S385
    #[test]
    fn a_slow_save_that_fails_is_told_once_it_ends() {
        let (mut adapter, disk, path) = on_a_busy_disk("adapter-settings-slow-failure");
        disk.fail_once();
        adapter.set_speaker_volume(&key(SPEAKERS), 20.0);
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "not known yet");
        disk.let_go();
        poll_until(&mut adapter, |adapter| !messages(adapter).is_empty());
        assert_eq!(messages(&adapter), [NoticeMessage::SettingsNotSaved]);
        adapter.set_speaker_volume(&key(SPEAKERS), 30.0);
        poll_until(&mut adapter, |adapter| messages(adapter).is_empty());
        assert_eq!(saved_volume(&path), Some(30.0));
    }

    // covers: S212
    #[test]
    fn settings_that_cant_be_saved_get_one_notice_until_a_save_works() {
        let dir = test_dir("adapter-settings-unsaved");
        let path = dir.join(settings::FILE_NAME);
        // A folder where the temporary file goes: every save fails.
        let blocked = crate::data_folder::temporary_path(&path);
        std::fs::create_dir(&blocked).expect("blocked");
        let mut adapter = launch(launch_audio(), &path);
        adapter.set_master_volume(64.0);
        assert!(adapter.poll(), "the notice shows");
        assert_eq!(messages(&adapter), [NoticeMessage::SettingsNotSaved]);
        // Told once: dismissed, it stays away while the saves keep failing.
        adapter.dismiss_all_notices();
        adapter.set_master_volume(65.0);
        adapter.poll();
        assert!(messages(&adapter).is_empty());
        // A save that works ends it; a failure after that tells again, and
        // the next save that works clears the notice.
        std::fs::remove_dir(&blocked).expect("unblocked");
        adapter.set_master_volume(66.0);
        adapter.poll();
        assert_eq!(SettingsFile::at(path.clone()).load().0.master_volume, 66.0);
        std::fs::create_dir(&blocked).expect("blocked");
        adapter.set_master_volume(67.0);
        adapter.poll();
        assert_eq!(messages(&adapter), [NoticeMessage::SettingsNotSaved]);
        std::fs::remove_dir(&blocked).expect("unblocked");
        adapter.set_master_volume(68.0);
        assert!(adapter.poll(), "the notice goes");
        assert!(messages(&adapter).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S212
    #[test]
    fn a_change_whose_save_failed_is_logged_once_and_saved_at_quit() {
        let dir = test_dir("adapter-settings-retry-at-quit");
        let path = dir.join(settings::FILE_NAME);
        // A folder where the temporary file goes, as when another process
        // holds the file during the rename.
        let blocked = crate::data_folder::temporary_path(&path);
        std::fs::create_dir(&blocked).expect("blocked");
        let log = DebugLog::new(Some(dir.join(FILE_NAME)));
        let file = SettingsFile::at(path.clone());
        let mut adapter =
            AudioAdapter::with_settings(launch_audio(), || "09.41".to_owned(), log.clone(), file);
        adapter.set_master_volume(64.0);
        adapter.poll();
        adapter.poll();
        adapter.poll();
        std::fs::remove_dir(&blocked).expect("unblocked");
        adapter.save_settings();
        assert_eq!(SettingsFile::at(path.clone()).load().0.master_volume, 64.0);
        assert!(log.flush(TEST_FLUSH));
        let messages = read_messages(&dir.join(FILE_NAME));
        let failures = messages
            .iter()
            .filter(|message| message.contains("settings: couldn't be saved"))
            .count();
        assert_eq!(failures, 1, "one attempt per change, not per poll");
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S212
    #[test]
    fn the_last_save_tells_whether_a_change_is_still_unsaved() {
        let dir = test_dir("adapter-settings-last-save");
        let path = dir.join(settings::FILE_NAME);
        let blocked = crate::data_folder::temporary_path(&path);
        std::fs::create_dir(&blocked).expect("blocked");
        let mut adapter = launch(launch_audio(), &path);
        adapter.set_master_volume(64.0);
        adapter.poll();
        assert!(!adapter.save_settings(), "the file is still blocked");
        std::fs::remove_dir(&blocked).expect("unblocked");
        assert!(adapter.save_settings());
        assert_eq!(SettingsFile::at(path.clone()).load().0.master_volume, 64.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S212
    #[test]
    fn the_last_save_of_a_run_that_saves_nothing_never_tells_saved() {
        let dir = test_dir("adapter-settings-last-save-skipped");
        let path = dir.join(settings::FILE_NAME);
        let file = SettingsFile::at(path.clone());
        let mut adapter = AudioAdapter::launched(
            launch_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
            file.load(),
            file,
            Some(crate::debug_log::NO_AUTO_CONNECT_VAR),
        );
        adapter.set_master_volume(64.0);
        adapter.poll();
        assert!(
            !adapter.save_settings(),
            "a run without auto-connect saves nothing"
        );
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S212
    #[test]
    fn a_change_whose_save_failed_is_saved_later_without_another_change() {
        let dir = test_dir("adapter-settings-retry-on-polls");
        let path = dir.join(settings::FILE_NAME);
        let blocked = crate::data_folder::temporary_path(&path);
        std::fs::create_dir(&blocked).expect("blocked");
        let log = DebugLog::new(Some(dir.join(FILE_NAME)));
        let file = SettingsFile::at(path.clone());
        let mut adapter =
            AudioAdapter::with_settings(launch_audio(), || "09.41".to_owned(), log.clone(), file);
        adapter.set_master_volume(64.0);
        for _ in 0..2 * SAVE_RETRY_POLLS {
            adapter.poll();
        }
        std::fs::remove_dir(&blocked).expect("unblocked");
        for _ in 0..SAVE_RETRY_POLLS {
            adapter.poll();
        }
        assert_eq!(SettingsFile::at(path.clone()).load().0.master_volume, 64.0);
        assert!(messages(&adapter).is_empty(), "the notice goes");
        assert!(log.flush(TEST_FLUSH));
        let failures = read_messages(&dir.join(FILE_NAME))
            .iter()
            .filter(|message| message.contains("settings: couldn't be saved"))
            .count();
        assert_eq!(failures, 1, "the retries are not logged");
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S212
    #[test]
    fn going_back_to_the_saved_settings_ends_a_failed_save() {
        let dir = test_dir("adapter-settings-back-to-saved");
        let path = dir.join(settings::FILE_NAME);
        let mut adapter = launch(launch_audio(), &path);
        adapter.set_master_volume(64.0);
        adapter.poll();
        let blocked = crate::data_folder::temporary_path(&path);
        std::fs::create_dir(&blocked).expect("blocked");
        adapter.set_master_volume(65.0);
        adapter.poll();
        assert_eq!(messages(&adapter), [NoticeMessage::SettingsNotSaved]);
        adapter.set_master_volume(64.0);
        assert!(adapter.poll(), "the notice goes");
        assert!(messages(&adapter).is_empty());
        // The value that failed, chosen again, is saved at once.
        std::fs::remove_dir(&blocked).expect("unblocked");
        adapter.set_master_volume(65.0);
        adapter.poll();
        assert_eq!(SettingsFile::at(path.clone()).load().0.master_volume, 65.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S393
    #[test]
    fn a_pairing_that_cant_be_saved_gets_a_notice_until_a_write_works() {
        use crate::audio::pairings::tests::sealer;
        let dir = test_dir("adapter-pairings-unsaved");
        let path = dir.join(crate::audio::pairings::FILE_NAME);
        // A folder where the file goes: nothing can be written there.
        std::fs::create_dir(&path).expect("the folder is made");
        let mut audio = launch_audio();
        let fake = FakeAirPlay::new();
        let (store, _) = PairingStore::open(path.clone(), sealer());
        audio.set_airplay_with_pairings(fake.link(), None, store);
        let tv = device(6, "Den TV", APPLE_TV_TXT);
        fake.appear(&tv);
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        let id = ap(&tv);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&tv, PairingEvent::PinRequested);
        adapter.poll();
        adapter.submit_pin(&id, "4821");
        fake.pairing(
            &tv,
            PairingEvent::Paired(credentials("0123456789ABCDEF", 0x11)),
        );
        assert!(adapter.poll());
        assert_eq!(messages(&adapter), [NoticeMessage::PairingsNotSaved]);
        assert!(
            adapter.snapshot().speaker(&id).unwrap().enabled,
            "paired for this run all the same"
        );
        // Writable again: the next write clears the notice.
        std::fs::remove_dir(&path).expect("the folder is removed");
        adapter.forget_pairing(&id);
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S385
    #[test]
    fn settings_unreadable_at_launch_get_a_notice_once_they_are_kept_aside() {
        let dir = test_dir("adapter-settings-kept-aside");
        let path = dir.join(settings::FILE_NAME);
        let held = dir.join("held");
        std::fs::write(&held, "the user's settings").expect("written");
        // Another program holds the file at launch (a folder stands in its
        // place), and lets go of it before the first save.
        std::fs::create_dir(&path).expect("the folder is made");
        let mut adapter = launch(launch_audio(), &path);
        assert!(messages(&adapter).is_empty(), "nothing kept aside yet");
        std::fs::remove_dir(&path).expect("the folder is removed");
        std::fs::rename(&held, &path).expect("moved back");
        adapter.set_master_volume(64.0);
        assert!(adapter.poll(), "the notice shows");
        let shown = messages(&adapter);
        let [NoticeMessage::SettingsKeptAside { file, newer: false }] = shown.as_slice() else {
            panic!("{shown:?}");
        };
        assert!(file.starts_with("settings.ignored-"), "{file}");
        assert_eq!(
            std::fs::read_to_string(dir.join(file)).expect("kept"),
            "the user's settings"
        );
        // Told once: dismissed, it stays away at the next saves.
        adapter.dismiss_all_notices();
        adapter.set_master_volume(65.0);
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S385
    #[test]
    fn a_damaged_settings_file_gets_its_notice_at_launch_naming_the_copy() {
        let dir = test_dir("adapter-settings-damaged-at-launch");
        let path = dir.join(settings::FILE_NAME);
        std::fs::write(&path, "{ the user's settings, cut short").expect("written");
        let mut adapter = launch(launch_audio(), &path);
        // Told at launch, though the user changes nothing.
        let shown = messages(&adapter);
        let [NoticeMessage::SettingsKeptAside { file, newer: false }] = shown.as_slice() else {
            panic!("{shown:?}");
        };
        assert!(file.starts_with("settings.ignored-"), "{file}");
        assert_eq!(
            std::fs::read_to_string(dir.join(file)).expect("kept"),
            "{ the user's settings, cut short"
        );
        // Told once: dismissed, it stays away, and the first save keeps no
        // other copy.
        adapter.dismiss_all_notices();
        adapter.poll();
        adapter.set_master_volume(64.0);
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        assert_eq!(
            crate::data_folder::copies_kept_aside(&dir, "settings.ignored").len(),
            1
        );
        assert_eq!(SettingsFile::at(path).load().0.master_volume, 64.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S385
    #[test]
    fn a_newer_settings_file_gets_its_notice_once_the_first_save_keeps_it_aside() {
        let dir = test_dir("adapter-settings-newer-kept-aside");
        let path = dir.join(settings::FILE_NAME);
        let newer = r#"{"version": 5000000000, "master_volume": 40}"#;
        std::fs::write(&path, newer).expect("written");
        let mut adapter = launch(launch_audio(), &path);
        assert!(messages(&adapter).is_empty(), "nothing kept aside yet");
        adapter.set_master_volume(64.0);
        assert!(adapter.poll(), "the notice shows");
        let shown = messages(&adapter);
        let [NoticeMessage::SettingsKeptAside { file, newer: true }] = shown.as_slice() else {
            panic!("{shown:?}");
        };
        assert!(file.starts_with("settings.newer-"), "{file}");
        assert_eq!(
            std::fs::read_to_string(dir.join(file)).expect("kept"),
            newer
        );
        // Told once: dismissed, it stays away at the next saves.
        adapter.dismiss_all_notices();
        adapter.set_master_volume(65.0);
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S385
    #[test]
    fn settings_unreadable_at_launch_get_their_notice_once_they_can_be_kept_aside_unchanged() {
        use crate::data_folder::KEEP_ASIDE_RETRY_POLLS;
        let dir = test_dir("adapter-settings-kept-aside-unchanged");
        let path = dir.join(settings::FILE_NAME);
        let held = dir.join("held");
        std::fs::write(&held, "the user's settings").expect("written");
        // Another program holds the file at launch (a folder stands in its
        // place), and lets go of it; the user changes nothing.
        std::fs::create_dir(&path).expect("the folder is made");
        let mut adapter = launch(launch_audio(), &path);
        assert!(messages(&adapter).is_empty(), "nothing kept aside yet");
        std::fs::remove_dir(&path).expect("the folder is removed");
        std::fs::rename(&held, &path).expect("moved back");
        for _ in 0..KEEP_ASIDE_RETRY_POLLS {
            adapter.poll();
        }
        let shown = messages(&adapter);
        let [NoticeMessage::SettingsKeptAside { file, newer: false }] = shown.as_slice() else {
            panic!("{shown:?}");
        };
        assert_eq!(
            std::fs::read_to_string(dir.join(file)).expect("kept"),
            "the user's settings"
        );
        // Nothing changed, so the file itself is left as it was; told once.
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "the user's settings"
        );
        adapter.dismiss_all_notices();
        for _ in 0..2 * KEEP_ASIDE_RETRY_POLLS {
            adapter.poll();
        }
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A folder in place of the settings file at launch (another program
    /// holds it), with the user's settings, master 64, the player as the
    /// source and the speakers on with auto-connect, waiting in `held`.
    fn launch_with_settings_held(name: &str) -> (AudioAdapter<MockBackend>, PathBuf, PathBuf) {
        launch_held_over(launch_audio(), name)
    }

    fn launch_held_over(
        audio: MockBackend,
        name: &str,
    ) -> (AudioAdapter<MockBackend>, PathBuf, PathBuf) {
        let dir = test_dir(name);
        let path = dir.join(settings::FILE_NAME);
        let users = Settings {
            master_volume: 64.0,
            source: SavedSource::App {
                executable: "player.exe".to_owned(),
                name: "Player".to_owned(),
            },
            outputs: BTreeMap::from([(
                SPEAKERS.to_owned(),
                SavedSpeaker {
                    enabled: true,
                    ..SavedSpeaker::default()
                },
            )]),
            auto_connect: BTreeSet::from([key(SPEAKERS)]),
            ..Settings::default()
        };
        std::fs::write(dir.join("held"), users.to_json()).expect("written");
        std::fs::create_dir(&path).expect("the folder is made");
        (launch(audio, &path), dir, path)
    }

    // covers: S212
    #[test]
    fn a_late_restore_keeps_pairs_and_cast_addresses_added_meanwhile_and_the_file_wins_per_key() {
        let mut adapter = adapter();
        adapter.input_pairs.insert("mic-a".to_owned(), 2);
        adapter.input_pairs.insert("mic-b".to_owned(), 1);
        adapter.cast_addresses.push("192.0.2.30".to_owned());
        adapter.restore(Settings {
            input_pairs: BTreeMap::from([("mic-a".to_owned(), 3)]),
            cast_addresses: vec!["192.0.2.20".to_owned()],
            ..Settings::default()
        });
        assert_eq!(
            adapter.input_pairs,
            BTreeMap::from([("mic-a".to_owned(), 3), ("mic-b".to_owned(), 1)])
        );
        assert_eq!(adapter.cast_addresses, ["192.0.2.20", "192.0.2.30"]);
    }

    // covers: S212
    #[test]
    fn a_session_already_capturing_the_files_app_keeps_its_capture_after_a_late_read() {
        use crate::data_folder::KEEP_ASIDE_RETRY_POLLS;
        let (mut adapter, dir, path) = launch_with_settings_held("adapter-settings-held-same-app");
        adapter.select_source(&player());
        turn_on(&mut adapter, SPEAKERS);
        let captures = adapter.audio.driver().captures_started().len();
        assert_eq!(
            adapter.audio.running_source(),
            Some(SourceId::App {
                root_pid: PLAYER_PID
            })
        );
        std::fs::remove_dir(&path).expect("the folder is removed");
        std::fs::rename(dir.join("held"), &path).expect("moved back");
        for _ in 0..KEEP_ASIDE_RETRY_POLLS {
            adapter.poll();
        }
        assert_eq!(adapter.snapshot().master_volume, 64.0, "read");
        assert_eq!(adapter.audio.driver().captures_started().len(), captures);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S212
    #[test]
    fn a_running_session_keeps_its_capture_when_held_settings_name_an_app_that_isnt_running() {
        use crate::data_folder::KEEP_ASIDE_RETRY_POLLS;
        let (mut adapter, dir, path) = launch_with_settings_held("adapter-settings-held-absent");
        let held = dir.join("held");
        let mut users = SettingsFile::at(held.clone()).load().0;
        users.source = SavedSource::App {
            executable: "gone.exe".to_owned(),
            name: "Gone".to_owned(),
        };
        std::fs::write(&held, users.to_json()).expect("written");
        turn_on(&mut adapter, SPEAKERS);
        assert_eq!(adapter.audio.running_source(), Some(SourceId::WholeSystem));
        std::fs::remove_dir(&path).expect("the folder is removed");
        std::fs::rename(&held, &path).expect("moved back");
        for _ in 0..KEEP_ASIDE_RETRY_POLLS {
            adapter.poll();
        }
        assert_eq!(adapter.snapshot().master_volume, 64.0, "read");
        assert_eq!(adapter.audio.running_source(), Some(SourceId::WholeSystem));
        assert!(
            matches!(&adapter.chosen, Chosen::App { executable, .. } if executable == "gone.exe"),
            "{:?}",
            adapter.chosen
        );
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S212
    #[test]
    fn held_settings_read_later_start_nothing_for_a_speaker_on_without_auto_connect() {
        use crate::data_folder::KEEP_ASIDE_RETRY_POLLS;
        let (mut adapter, dir, path) = launch_with_settings_held("adapter-settings-held-no-auto");
        let held = dir.join("held");
        let mut users = SettingsFile::at(held.clone()).load().0;
        users.auto_connect.clear();
        std::fs::write(&held, users.to_json()).expect("written");
        std::fs::remove_dir(&path).expect("the folder is removed");
        std::fs::rename(&held, &path).expect("moved back");
        for _ in 0..KEEP_ASIDE_RETRY_POLLS {
            adapter.poll();
        }
        assert_eq!(adapter.snapshot().master_volume, 64.0);
        assert_eq!(adapter.audio.running_source(), None, "as at launch");
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S212
    #[test]
    fn a_settings_file_held_at_launch_is_applied_once_it_can_be_read() {
        use crate::data_folder::KEEP_ASIDE_RETRY_POLLS;
        let (mut adapter, dir, path) = launch_with_settings_held("adapter-settings-held");
        assert_eq!(adapter.snapshot().master_volume, 100.0, "the defaults");
        std::fs::remove_dir(&path).expect("the folder is removed");
        std::fs::rename(dir.join("held"), &path).expect("moved back");
        for _ in 0..KEEP_ASIDE_RETRY_POLLS {
            adapter.poll();
        }
        assert_eq!(adapter.snapshot().master_volume, 64.0);
        assert!(
            matches!(adapter.chosen, Chosen::App { .. }),
            "{:?}",
            adapter.chosen
        );
        assert_eq!(
            adapter.audio.running_source(),
            Some(SourceId::App {
                root_pid: PLAYER_PID
            }),
            "the auto-connect speakers start streaming, as at launch"
        );
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        assert!(crate::data_folder::copies_kept_aside(&dir, "settings.ignored").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    // A crash left Windows' default on the silent endpoint and its record
    // in a settings file another program held at the next launch: the late
    // read runs the restore again before the next save.
    // covers: S212, S469
    #[test]
    fn a_restore_record_in_settings_held_at_launch_puts_the_default_back_once_read() {
        use crate::audio::default_output::tests as switch_fakes;
        use crate::audio::test_cells::SyncRefCell;
        use crate::data_folder::KEEP_ASIDE_RETRY_POLLS;
        let (mut adapter, dir, path) = launch_with_settings_held("adapter-settings-held-record");
        let held = dir.join("held");
        let mut users = SettingsFile::at(held.clone()).load().0;
        users.default_output = Some(switch_fakes::the_record());
        std::fs::write(&held, users.to_json()).expect("written");
        let calls = switch_fakes::Calls::default();
        let fake =
            switch_fakes::Shared(Arc::new(SyncRefCell::new(switch_fakes::Fake::new(&calls))));
        fake.0.borrow_mut().console = Some(switch_fakes::CABLE.to_owned());
        fake.0.borrow_mut().multimedia = Some(switch_fakes::CABLE.to_owned());
        let store = settings::DefaultRecordFile(Some(path.clone()));
        adapter
            .audio_mut()
            .set_default_switch(Box::new(fake.clone()), Box::new(store));
        std::fs::remove_dir(&path).expect("the folder is removed");
        std::fs::rename(&held, &path).expect("moved back");
        for _ in 0..KEEP_ASIDE_RETRY_POLLS {
            adapter.poll();
        }
        adapter.set_speaker_volume(&key(SPEAKERS), 40.0);
        adapter.poll();
        let back = Some(switch_fakes::SPEAKERS.to_owned());
        assert_eq!(fake.0.borrow().console, back);
        assert_eq!(fake.0.borrow().multimedia, back);
        assert_eq!(SettingsFile::at(path).load().0.default_output, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S212, S469
    #[test]
    fn a_restore_record_held_only_at_the_launchs_first_read_puts_the_default_back() {
        use crate::audio::default_output::tests as switch_fakes;
        use crate::audio::test_cells::SyncRefCell;
        let dir = test_dir("adapter-settings-held-first-read");
        let path = dir.join(settings::FILE_NAME);
        std::fs::create_dir(&path).expect("the folder is made");
        let calls = switch_fakes::Calls::default();
        let fake =
            switch_fakes::Shared(Arc::new(SyncRefCell::new(switch_fakes::Fake::new(&calls))));
        fake.0.borrow_mut().console = Some(switch_fakes::CABLE.to_owned());
        fake.0.borrow_mut().multimedia = Some(switch_fakes::CABLE.to_owned());
        let mut audio = launch_audio();
        let store = settings::DefaultRecordFile(Some(path.clone()));
        audio.set_default_switch(Box::new(fake.clone()), Box::new(store));
        // The other program lets go before the settings are read.
        std::fs::remove_dir(&path).expect("the folder is removed");
        let users = Settings {
            default_output: Some(switch_fakes::the_record()),
            ..Settings::default()
        };
        std::fs::write(&path, users.to_json()).expect("written");
        let mut adapter = launch(audio, &path);
        adapter.set_speaker_volume(&key(SPEAKERS), 40.0);
        adapter.poll();
        let back = Some(switch_fakes::SPEAKERS.to_owned());
        assert_eq!(fake.0.borrow().console, back);
        assert_eq!(fake.0.borrow().multimedia, back);
        assert_eq!(SettingsFile::at(path).load().0.default_output, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S212, S469, S471
    #[test]
    fn a_save_keeps_the_restore_records_no_restore_could_read_yet() {
        use crate::audio::app_output::tests as app_fakes;
        use crate::audio::app_output::{AppRecord, Previous, render_interface};
        use crate::audio::default_output::tests as switch_fakes;
        use crate::audio::test_cells::SyncRefCell;
        let dir = test_dir("adapter-records-unread");
        let path = dir.join(settings::FILE_NAME);
        let silent = render_interface(switch_fakes::CABLE);
        let users = Settings {
            default_output: Some(switch_fakes::the_record()),
            app_output: Some(AppRecord {
                silent: silent.clone(),
                apps: vec![Previous {
                    recorded: 1,
                    exe: "player.exe".into(),
                    path: String::new(),
                    console: String::new(),
                    multimedia: String::new(),
                    target: silent,
                }],
                ..AppRecord::default()
            }),
            ..Settings::default()
        };
        std::fs::write(&path, users.to_json()).expect("written");
        // Another program holds the file at every read but the settings' own.
        let calls = switch_fakes::Calls::default();
        let mut switch_store = switch_fakes::Store::new(&calls);
        switch_store.record = users.default_output.clone();
        switch_store.held = true;
        let switch_store = switch_fakes::Shared(Arc::new(SyncRefCell::new(switch_store)));
        let app_store = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Store {
            calls: app_fakes::Calls::default(),
            record: users.app_output.clone(),
            failing: true,
        })));
        let player = [app_fakes::process(PLAYER_PID, "player.exe")];
        let mut audio = launch_audio();
        audio.set_default_switch(
            Box::new(switch_fakes::Fake::new(&calls)),
            Box::new(switch_store.clone()),
        );
        audio.set_app_output(
            Box::new(app_fakes::Fake::new(&app_fakes::Calls::default(), &player)),
            Box::new(app_store.clone()),
        );
        let mut adapter = launch(audio, &path);
        adapter.set_speaker_volume(&key(SPEAKERS), 40.0);
        adapter.poll();
        let on_disk = SettingsFile::at(path.clone()).load().0;
        assert_eq!(on_disk.outputs[SPEAKERS].volume, 40.0, "saved");
        assert_eq!(on_disk.default_output, users.default_output);
        assert_eq!(on_disk.app_output, users.app_output);
        switch_store.0.borrow_mut().held = false;
        app_store.0.borrow_mut().failing = false;
        adapter.audio_mut().restore_after_late_read();
        adapter.poll();
        let on_disk = SettingsFile::at(path).load().0;
        assert_eq!(on_disk.default_output, None);
        assert_eq!(on_disk.app_output, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S212, S493
    #[test]
    fn a_late_read_never_moves_or_unmutes_the_computers_volume() {
        use crate::audio::mock::VolumeWrite;
        use crate::data_folder::KEEP_ASIDE_RETRY_POLLS;
        for streams in [false, true] {
            let mut audio = launch_audio();
            audio.read_decibels(false);
            audio.set_default_output(SPEAKERS);
            audio.set_output_level(SPEAKERS, 0.3);
            audio.mute_output(SPEAKERS, true);
            let name = format!("adapter-settings-held-volume-{streams}");
            let (mut adapter, dir, path) = launch_held_over(audio, &name);
            if streams {
                turn_on(&mut adapter, SPEAKERS);
            }
            adapter.poll();
            std::fs::remove_dir(&path).expect("the folder is removed");
            std::fs::rename(dir.join("held"), &path).expect("moved back");
            for _ in 0..KEEP_ASIDE_RETRY_POLLS {
                adapter.poll();
            }
            assert!(matches!(adapter.chosen, Chosen::App { .. }), "read");
            assert!((adapter.snapshot().master_volume - 30.0).abs() < 0.01);
            for write in adapter.audio.volume_record().writes() {
                let moves = match &write {
                    VolumeWrite::Level { level, .. } => (level - 0.3).abs() > 1e-6,
                    VolumeWrite::Unmute { .. } => true,
                    VolumeWrite::Mute { .. } => false,
                };
                assert!(!moves, "streams {streams}: {write:?}");
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    // covers: S212
    #[test]
    fn a_session_running_when_held_settings_are_read_moves_to_their_source() {
        use crate::data_folder::KEEP_ASIDE_RETRY_POLLS;
        let (mut adapter, dir, path) = launch_with_settings_held("adapter-settings-held-running");
        turn_on(&mut adapter, SPEAKERS);
        assert!(adapter.running());
        std::fs::remove_dir(&path).expect("the folder is removed");
        std::fs::rename(dir.join("held"), &path).expect("moved back");
        for _ in 0..KEEP_ASIDE_RETRY_POLLS {
            adapter.poll();
        }
        assert_eq!(adapter.snapshot().master_volume, 64.0);
        assert_eq!(
            adapter.audio.running_source(),
            Some(SourceId::App {
                root_pid: PLAYER_PID
            })
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S212
    #[test]
    fn a_change_while_the_settings_file_is_held_never_saves_the_defaults_over_it() {
        let (mut adapter, dir, path) = launch_with_settings_held("adapter-settings-held-change");
        adapter.set_speaker_volume(&key(SPEAKERS), 30.0);
        adapter.poll();
        std::fs::remove_dir(&path).expect("the folder is removed");
        std::fs::rename(dir.join("held"), &path).expect("moved back");
        adapter.set_speaker_volume(&key(SPEAKERS), 40.0);
        adapter.poll();
        adapter.poll();
        assert_eq!(adapter.snapshot().master_volume, 64.0);
        assert_eq!(SettingsFile::at(path).load().0.master_volume, 64.0);
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The adapter over AirPlay with the pairings in `path`, and the fake
    /// sender behind it.
    fn launch_with_pairings(path: &std::path::Path) -> (AudioAdapter<MockBackend>, FakeAirPlay) {
        use crate::audio::pairings::tests::sealer;
        let mut audio = launch_audio();
        let fake = FakeAirPlay::new();
        let (store, _) = PairingStore::open(path.to_path_buf(), sealer());
        audio.set_airplay_with_pairings(fake.link(), None, store);
        let adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        (adapter, fake)
    }

    // covers: S397
    #[test]
    fn damaged_pairings_get_their_notice_at_launch_naming_the_copy() {
        let dir = test_dir("adapter-pairings-damaged-at-launch");
        let path = dir.join(crate::audio::pairings::FILE_NAME);
        std::fs::write(&path, b"no pairings in here").expect("written");
        let (mut adapter, _fake) = launch_with_pairings(&path);
        // Told at the first poll, with no pairing made.
        adapter.poll();
        let shown = messages(&adapter);
        let [NoticeMessage::PairingsKeptAside { file }] = shown.as_slice() else {
            panic!("{shown:?}");
        };
        assert!(file.starts_with("airplay-pairings.ignored-"), "{file}");
        assert_eq!(
            std::fs::read(dir.join(file)).expect("kept"),
            b"no pairings in here"
        );
        adapter.dismiss_all_notices();
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S397
    #[test]
    fn pairings_unreadable_at_launch_get_their_notice_once_they_can_be_kept_aside_unchanged() {
        use crate::data_folder::KEEP_ASIDE_RETRY_POLLS;
        let dir = test_dir("adapter-pairings-kept-aside-unchanged");
        let path = dir.join(crate::audio::pairings::FILE_NAME);
        // Another program holds the file at launch (a folder stands in its
        // place), and lets go of it; nothing is paired meanwhile.
        std::fs::create_dir(&path).expect("the folder is made");
        let (mut adapter, _fake) = launch_with_pairings(&path);
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "nothing kept aside yet");
        std::fs::remove_dir(&path).expect("the folder is removed");
        std::fs::write(&path, b"the pairings made before").expect("written");
        for _ in 0..KEEP_ASIDE_RETRY_POLLS {
            adapter.poll();
        }
        let shown = messages(&adapter);
        let [NoticeMessage::PairingsKeptAside { file }] = shown.as_slice() else {
            panic!("{shown:?}");
        };
        assert_eq!(
            std::fs::read(dir.join(file)).expect("kept"),
            b"the pairings made before"
        );
        assert_eq!(
            std::fs::read(&path).expect("read"),
            b"the pairings made before"
        );
        adapter.dismiss_all_notices();
        for _ in 0..2 * KEEP_ASIDE_RETRY_POLLS {
            adapter.poll();
        }
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S397
    #[test]
    fn pairings_unreadable_at_launch_get_a_notice_once_they_are_kept_aside() {
        use crate::audio::pairings::tests::sealer;
        let dir = test_dir("adapter-pairings-kept-aside");
        let path = dir.join(crate::audio::pairings::FILE_NAME);
        // Another program holds the file at launch (a folder stands in its
        // place), and lets go of it before the first pairing.
        std::fs::create_dir(&path).expect("the folder is made");
        let mut audio = launch_audio();
        let fake = FakeAirPlay::new();
        let (store, _) = PairingStore::open(path.clone(), sealer());
        audio.set_airplay_with_pairings(fake.link(), None, store);
        std::fs::remove_dir(&path).expect("the folder is removed");
        std::fs::write(&path, b"the pairings made before").expect("written");
        let tv = device(6, "Den TV", APPLE_TV_TXT);
        fake.appear(&tv);
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        let id = ap(&tv);
        adapter.set_speaker_enabled(&id, true);
        fake.pairing(&tv, PairingEvent::PinRequested);
        adapter.poll();
        adapter.submit_pin(&id, "4821");
        fake.pairing(
            &tv,
            PairingEvent::Paired(credentials("0123456789ABCDEF", 0x11)),
        );
        assert!(adapter.poll());
        let shown = messages(&adapter);
        let [NoticeMessage::PairingsKeptAside { file }] = shown.as_slice() else {
            panic!("{shown:?}");
        };
        assert!(file.starts_with("airplay-pairings.ignored-"), "{file}");
        assert_eq!(
            std::fs::read(dir.join(file)).expect("kept"),
            b"the pairings made before"
        );
        // Told once: dismissed, it stays away at the next writes.
        adapter.dismiss_all_notices();
        adapter.forget_pairing(&id);
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A start right after a stop waits until the old session has faded out.
    fn poll_until_cast_starts(
        adapter: &mut AudioAdapter<MockBackend>,
        fake: &FakeCast,
        count: usize,
    ) {
        let until = Instant::now() + Duration::from_secs(5);
        while fake.state().started.len() < count && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
            adapter.poll();
        }
    }

    /// The two outputs, and Kitchen and Living Room as Google Cast speakers.
    fn cast_adapter() -> (AudioAdapter<MockBackend>, FakeCast) {
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        audio.connect_output(HEADPHONES, "Headphones");
        let fake = FakeCast::default();
        fake.announce(CAST_KITCHEN, "Kitchen", DEVICE_PORT);
        fake.announce(CAST_LIVING, "Living Room", DEVICE_PORT);
        audio.set_cast(fake.link());
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        adapter.poll();
        (adapter, fake)
    }

    // covers: S392
    #[test]
    fn a_gone_cast_speaker_keeps_its_name_only_while_settings_name_it() {
        let (mut adapter, fake) = cast_adapter();
        adapter.rename_speaker(&cc(CAST_KITCHEN), "Pantry");
        fake.withdraw(CAST_KITCHEN, "Kitchen");
        fake.withdraw(CAST_LIVING, "Living Room");
        adapter.poll();
        assert!(adapter.snapshot().speaker(&cc(CAST_LIVING)).is_none());
        let names = &adapter.cast_names;
        assert!(!names.contains_key(CAST_LIVING), "{names:?}");
        assert_eq!(names.get(CAST_KITCHEN).map(String::as_str), Some("Kitchen"));
    }

    /// A launch with the settings in `path` and the Cast speakers
    /// `announced`.
    fn cast_launch(
        path: &std::path::Path,
        announced: &[(&str, &str)],
        skip_auto_connect: bool,
    ) -> (AudioAdapter<MockBackend>, FakeCast) {
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        let fake = FakeCast::default();
        for (id, name) in announced {
            fake.announce(id, name, DEVICE_PORT);
        }
        audio.set_cast(fake.link());
        let file = SettingsFile::at(path.to_path_buf());
        let clock = || "09.41".to_owned();
        let mut adapter = AudioAdapter::launched(
            audio,
            clock,
            DebugLog::default(),
            file.load(),
            file,
            skip_auto_connect.then_some(crate::debug_log::NO_AUTO_CONNECT_VAR),
        );
        adapter.poll();
        (adapter, fake)
    }

    // covers: C112
    #[test]
    fn a_cast_speaker_on_at_quit_turns_on_again_once_listed_after_a_relaunch() {
        let dir = test_dir("adapter-cast-on-kept");
        let path = dir.join(settings::FILE_NAME);
        let relaunch = |announced: &[(&str, &str)], skip| cast_launch(&path, announced, skip);
        let (mut adapter, _fake) = relaunch(&[(CAST_KITCHEN, "Kitchen")], false);
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        assert!(adapter.save_settings());

        let (mut adapter, _fake) = relaunch(&[], false);
        assert!(!adapter.audio.cast_on(), "not on before it is listed");
        assert!(adapter.save_settings(), "kept while not listed");
        let (mut adapter, fake) = relaunch(&[], false);
        fake.announce(CAST_KITCHEN, "Kitchen", DEVICE_PORT);
        adapter.poll();
        assert!(speaker_of(&adapter, &cc(CAST_KITCHEN)).enabled);

        let (adapter, _fake) = relaunch(&[(CAST_KITCHEN, "Kitchen")], true);
        assert!(!speaker_of(&adapter, &cc(CAST_KITCHEN)).enabled);

        let (mut adapter, fake) = relaunch(&[(CAST_LIVING, "Living Room")], false);
        adapter.set_speaker_enabled(&cc(CAST_LIVING), true);
        fake.announce(CAST_KITCHEN, "Kitchen", DEVICE_PORT);
        adapter.poll();
        assert!(speaker_of(&adapter, &cc(CAST_LIVING)).enabled);
        assert!(
            !speaker_of(&adapter, &cc(CAST_KITCHEN)).enabled,
            "the user's pick wins"
        );
        fake.report(cast_ended(1, SessionEnd::Stopped));
        adapter.poll();
        assert_eq!(adapter.current_settings().cast_on, None, "off on its own");
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: C151
    #[test]
    fn every_way_to_switch_a_cast_speaker_on_is_a_start_the_user_asked_for() {
        type Way = (&'static str, fn(&mut AudioAdapter<MockBackend>));
        let ways: [Way; 7] = [
            ("its switch", |adapter| {
                adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
            }),
            ("its switch on the phone", |adapter| {
                adapter.set_speaker_enabled_from_phone(&cc(CAST_KITCHEN), true);
            }),
            ("its zone", |adapter| adapter.toggle_zone("zone:1")),
            ("its zone on the phone", |adapter| {
                adapter.toggle_zone_from_phone("zone:1", &[]);
            }),
            ("a preset", |adapter| {
                adapter.recall_preset("preset:1");
            }),
            ("a preset on the phone", |adapter| {
                adapter.recall_preset_from_phone("preset:1", &[]);
            }),
            ("Only This Speaker", |adapter| {
                adapter.only_this_speaker(&cc(CAST_KITCHEN));
            }),
        ];
        for (way, switch_on) in ways {
            for streaming in [false, true] {
                let (mut adapter, fake) = cast_adapter();
                adapter.restore(Settings {
                    speaker_zones: vec![zone(vec![key(SPEAKERS), cc(CAST_KITCHEN)])],
                    speaker_presets: vec![saved_preset(&[(cc(CAST_KITCHEN), None)])],
                    ..Settings::default()
                });
                adapter.poll();
                if streaming {
                    turn_on(&mut adapter, HEADPHONES);
                }
                switch_on(&mut adapter);
                adapter.poll();
                assert_eq!(
                    fake.state().clicked,
                    [true],
                    "{way}, streaming before it: {streaming}"
                );
            }
        }
    }

    // covers: C112, C151
    #[test]
    fn a_cast_start_the_user_didnt_ask_for_says_so() {
        let dir = test_dir("adapter-cast-not-clicked");
        let path = dir.join(settings::FILE_NAME);
        let kitchen = [(CAST_KITCHEN, "Kitchen")];
        let (mut adapter, _fake) = cast_launch(&path, &kitchen, false);
        adapter.set_auto_connect(&key(SPEAKERS), true);
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        assert!(adapter.save_settings());
        let (mut adapter, fake) = cast_launch(&path, &kitchen, false);
        adapter.poll();
        assert!(adapter.running(), "auto-connect started the stream");
        assert_eq!(fake.state().clicked, [false], "on at the last quit");
        let _ = std::fs::remove_dir_all(dir);

        let (mut adapter, fake) = cast_adapter();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        adapter.set_running(false);
        turn_on(&mut adapter, SPEAKERS);
        poll_until_cast_starts(&mut adapter, &fake, 2);
        assert_eq!(
            fake.state().clicked,
            [true, false],
            "another speaker's switch started the stream"
        );
        adapter.set_running(false);
        adapter.set_running(true);
        poll_until_cast_starts(&mut adapter, &fake, 3);
        assert_eq!(
            fake.state().clicked,
            [true, false, true],
            "the user started the stream"
        );
    }

    // covers: C112
    #[test]
    fn a_cast_speaker_saved_as_on_stays_off_when_hidden_and_stays_saved_without_a_cast_sender() {
        let (mut adapter, _fake) = cast_adapter();
        adapter.restore(Settings {
            cast_on: Some(CAST_KITCHEN.to_owned()),
            hidden_speakers: vec![SavedHidden {
                key: cc(CAST_KITCHEN),
                name: "Kitchen".to_owned(),
                kind: "Google Cast".to_owned(),
            }],
            ..Settings::default()
        });
        adapter.poll();
        assert!(!adapter.audio.cast_on());

        let mut adapter = AudioAdapter::new(
            MockBackend::empty(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        adapter.restore(Settings {
            cast_on: Some(CAST_KITCHEN.to_owned()),
            ..Settings::default()
        });
        assert_eq!(
            adapter.current_settings().cast_on.as_deref(),
            Some(CAST_KITCHEN)
        );
    }

    // covers: C112
    #[test]
    fn a_speaker_added_by_address_on_at_quit_turns_on_when_a_browse_finds_it_first() {
        let dir = test_dir("adapter-cast-on-by-address");
        let path = dir.join(settings::FILE_NAME);
        let den = "00112233445566778899aabbccddeeff";
        let (mut adapter, _fake) = cast_launch(&path, &[], false);
        adapter.set_cast_probe(|_| true);
        assert_eq!(adapter.add_cast_address("192.0.2.31"), Ok(()));
        adapter.set_speaker_enabled(&cc_address("192.0.2.31"), true);
        assert!(adapter.save_settings());
        let before_found = dir.join("before-found.json");
        std::fs::copy(&path, &before_found).expect("copied");

        // Its address doesn't answer yet when the browse finds it.
        let (mut adapter, fake) = cast_launch(&path, &[], false);
        fake.announce_at(
            den,
            "Den",
            DEVICE_PORT,
            std::net::Ipv4Addr::new(192, 0, 2, 31),
        );
        adapter.poll();
        assert!(speaker_of(&adapter, &cc(den)).enabled);

        // Hidden before it is found, it stays off.
        let (mut adapter, fake) = cast_launch(&before_found, &[], false);
        adapter.hide_speaker(&cc_address("192.0.2.31"), "Google Cast");
        fake.announce_at(
            den,
            "Den",
            DEVICE_PORT,
            std::net::Ipv4Addr::new(192, 0, 2, 31),
        );
        adapter.poll();
        assert!(!adapter.audio.cast_on());
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S246, S252
    #[test]
    fn an_offline_cast_speaker_saved_as_on_stays_off_once_online_after_a_preset_left_it_out_or_its_zone_went_off()
     {
        let dir = test_dir("adapter-cast-saved-on-recall");
        let path = dir.join(settings::FILE_NAME);
        let den = "00112233445566778899aabbccddeeff";
        let (mut adapter, _fake) = cast_launch(&path, &[], false);
        adapter.set_cast_probe(|_| true);
        assert_eq!(adapter.add_cast_address("192.0.2.31"), Ok(()));
        turn_on(&mut adapter, SPEAKERS);
        adapter.save_preset("Desk").expect("saved");
        adapter.add_zone("Den", &[key(SPEAKERS), cc_address("192.0.2.31")]);
        adapter.set_speaker_enabled(&cc_address("192.0.2.31"), true);
        assert!(adapter.save_settings());
        let comes_online = |fake: &FakeCast, adapter: &mut AudioAdapter<MockBackend>| {
            let at = std::net::Ipv4Addr::new(192, 0, 2, 31);
            fake.announce_at(den, "Den", DEVICE_PORT, at);
            adapter.poll();
            speaker_of(adapter, &cc(den)).enabled
        };

        let copy = |name: &str| {
            let copy = dir.join(name);
            std::fs::copy(&path, &copy).expect("copied");
            copy
        };
        let (preset, zone_off, zone_on) = (copy("preset.json"), copy("off.json"), copy("on.json"));
        let (mut adapter, fake) = cast_launch(&preset, &[], false);
        adapter.recall_preset("preset:1");
        assert!(!comes_online(&fake, &mut adapter), "the preset left it out");

        let (mut adapter, fake) = cast_launch(&zone_off, &[], false);
        adapter.set_running(true);
        adapter.toggle_zone("zone:1");
        assert!(!enabled(&adapter, SPEAKERS), "the zone went off");
        assert!(!comes_online(&fake, &mut adapter), "its zone went off");

        let (mut adapter, fake) = cast_launch(&zone_on, &[], false);
        adapter.set_running(false);
        adapter.toggle_zone("zone:1");
        assert!(adapter.running(), "the zone went on");
        assert!(comes_online(&fake, &mut adapter), "its zone went on");
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: C18, C112
    #[test]
    fn an_offline_cast_speaker_saved_as_on_stays_off_once_online_after_its_address_was_removed() {
        let dir = test_dir("adapter-cast-saved-on-removed");
        let path = dir.join(settings::FILE_NAME);
        let den = "00112233445566778899aabbccddeeff";
        let at = std::net::Ipv4Addr::new(192, 0, 2, 31);
        let (mut adapter, fake) = cast_launch(&path, &[], false);
        adapter.set_cast_probe(|_| true);
        assert_eq!(adapter.add_cast_address("192.0.2.31"), Ok(()));
        adapter.set_speaker_enabled(&cc_address("192.0.2.31"), true);
        assert!(adapter.save_settings());
        let before_found = dir.join("before-found.json");
        std::fs::copy(&path, &before_found).expect("copied");
        fake.announce_at(den, "Den", DEVICE_PORT, at);
        adapter.poll();
        assert!(adapter.save_settings());

        for (file, id) in [(&before_found, cc_address("192.0.2.31")), (&path, cc(den))] {
            let (mut adapter, fake) = cast_launch(file, &[], false);
            assert!(adapter.current_settings().cast_on.is_some(), "{id}");
            adapter.remove_cast_address(&id);
            assert_eq!(adapter.current_settings().cast_on, None, "{id}");
            fake.announce_at(den, "Den", DEVICE_PORT, at);
            adapter.poll();
            assert!(!speaker_of(&adapter, &cc(den)).enabled, "{id}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S252
    #[test]
    fn a_preset_without_the_cast_speaker_saved_as_on_drops_it_without_a_cast_sender() {
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        adapter.restore(Settings {
            cast_on: Some(CAST_KITCHEN.to_owned()),
            speaker_presets: vec![saved_preset(&[(key(SPEAKERS), None)])],
            ..Settings::default()
        });
        adapter.recall_preset("preset:1");
        assert_eq!(adapter.current_settings().cast_on, None);
    }

    // covers: S246
    #[test]
    fn a_zone_switched_off_drops_its_cast_member_saved_as_on_without_a_cast_sender() {
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        adapter.restore(Settings {
            cast_on: Some(CAST_KITCHEN.to_owned()),
            speaker_zones: vec![zone(vec![key(SPEAKERS), cc(CAST_KITCHEN)])],
            ..Settings::default()
        });
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_running(true);
        adapter.toggle_zone("zone:1");
        assert!(!enabled(&adapter, SPEAKERS), "the zone went off");
        assert_eq!(adapter.current_settings().cast_on, None);
    }

    // covers: S246
    #[test]
    fn a_zone_click_drops_the_mark_of_a_cast_member_it_passes_over_and_keeps_one_outside_the_zone()
    {
        let dir = test_dir("adapter-cast-saved-on-passed-over");
        let path = dir.join(settings::FILE_NAME);
        let den = "00112233445566778899aabbccddeeff";
        let kitchen = [(CAST_KITCHEN, "Kitchen")];
        let (mut adapter, _fake) = cast_launch(&path, &kitchen, false);
        adapter.set_cast_probe(|_| true);
        assert_eq!(adapter.add_cast_address("192.0.2.31"), Ok(()));
        adapter.add_zone("Den", &[cc(CAST_KITCHEN), cc_address("192.0.2.31")]);
        adapter.add_zone("Desk", &[key(SPEAKERS)]);
        adapter.set_speaker_enabled(&cc_address("192.0.2.31"), true);
        assert!(adapter.save_settings());
        let comes_online = |fake: &FakeCast, adapter: &mut AudioAdapter<MockBackend>| {
            let at = std::net::Ipv4Addr::new(192, 0, 2, 31);
            fake.announce_at(den, "Den", DEVICE_PORT, at);
            adapter.poll();
            speaker_of(adapter, &cc(den)).enabled
        };
        let outside = dir.join("outside.json");
        std::fs::copy(&path, &outside).expect("copied");

        let (mut adapter, fake) = cast_launch(&path, &kitchen, false);
        adapter.toggle_zone("zone:1");
        assert!(
            speaker_of(&adapter, &cc(CAST_KITCHEN)).enabled,
            "one Cast speaker at a time"
        );
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), false);
        assert!(
            !comes_online(&fake, &mut adapter),
            "the click passed it over"
        );

        let (mut adapter, fake) = cast_launch(&outside, &kitchen, false);
        adapter.toggle_zone("zone:2");
        assert!(
            comes_online(&fake, &mut adapter),
            "outside the zone, it keeps its mark"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: C18
    #[test]
    fn a_speaker_added_by_address_keeps_the_id_a_browse_found_across_a_relaunch_with_no_browse() {
        let dir = test_dir("adapter-cast-found-kept");
        let path = dir.join(settings::FILE_NAME);
        let at = |fake: &FakeCast, id: &str| {
            fake.announce_at(
                id,
                "Den",
                DEVICE_PORT,
                std::net::Ipv4Addr::new(192, 0, 2, 31),
            );
        };
        let (mut adapter, fake) = cast_launch(&path, &[], false);
        adapter.set_cast_probe(|_| true);
        assert_eq!(adapter.add_cast_address("192.0.2.31"), Ok(()));
        at(&fake, DEN);
        adapter.poll();
        adapter.rename_speaker(&cc(DEN), "Study");
        assert!(adapter.save_settings());

        let (mut adapter, fake) = cast_launch(&path, &[], false);
        let state = adapter.snapshot();
        assert!(state.speaker(&cc_address("192.0.2.31")).is_none());
        assert_eq!(speaker_of(&adapter, &cc(DEN)).name, "Study");

        // Another speaker that gets the address is not taken for the one added.
        at(&fake, CAST_KITCHEN);
        adapter.poll();
        assert!(adapter.save_settings());
        let (mut adapter, _fake) = cast_launch(&path, &[], false);
        assert!(adapter.snapshot().speaker(&cc(CAST_KITCHEN)).is_none());
        assert_eq!(speaker_of(&adapter, &cc(DEN)).name, "Study");

        adapter.remove_cast_address(&cc(DEN));
        assert!(adapter.save_settings());
        let saved = std::fs::read_to_string(&path).expect("saved");
        assert!(!saved.contains("192.0.2.31"), "{saved}");
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: C18
    #[test]
    fn an_address_added_for_a_listed_speaker_keeps_its_id_across_a_relaunch_with_no_browse() {
        let dir = test_dir("adapter-cast-listed-address");
        let path = dir.join(settings::FILE_NAME);
        let (mut adapter, fake) = cast_launch(&path, &[], false);
        fake.announce_at(
            DEN,
            "Den",
            DEVICE_PORT,
            std::net::Ipv4Addr::new(192, 0, 2, 31),
        );
        adapter.poll();
        adapter.set_cast_probe(|_| true);
        assert_eq!(adapter.add_cast_address("192.0.2.31"), Ok(()));
        adapter.rename_speaker(&cc(DEN), "Study");
        assert!(adapter.save_settings());

        let (adapter, _fake) = cast_launch(&path, &[], false);
        let state = adapter.snapshot();
        assert!(state.speaker(&cc_address("192.0.2.31")).is_none());
        assert_eq!(
            state.speaker(&cc(DEN)).map(|row| row.name.as_str()),
            Some("Study")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: C152
    #[test]
    fn a_cast_device_found_in_use_or_in_standby_says_which_on_its_row() {
        let said = || "active input false, standby true, no app".to_owned();
        for (found, row) in [
            (LaunchError::InUse(said()), ui_model::Waiting::Taken),
            (LaunchError::Standby(said()), ui_model::Waiting::Standby),
        ] {
            let (mut adapter, fake) = cast_adapter();
            adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
            adapter.poll();
            fake.report(HostEvent::Ended {
                attempt: AttemptId(1),
                device: cast_device(CAST_KITCHEN),
                end: SessionEnd::Failed(CastSessionError::Launch(found)),
            });
            adapter.poll();
            adapter.poll();
            let waiting = |adapter: &AudioAdapter<MockBackend>| {
                let state = adapter.snapshot();
                state.speaker(&cc(CAST_KITCHEN)).unwrap().waiting
            };
            assert_eq!(waiting(&adapter), Some(row));
            assert_eq!(messages(&adapter), []);

            adapter.set_speaker_enabled(&cc(CAST_KITCHEN), false);
            assert_eq!(waiting(&adapter), None, "off");
            adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
            poll_until_cast_starts(&mut adapter, &fake, 2);
            assert_eq!(waiting(&adapter), None, "on again");
            assert_eq!(fake.state().clicked, [true, true]);
        }
    }

    // The TV's row says In use or Standby and the user picks it, while another
    // speaker plays on or none does. The zone click needs a member to switch on.
    // covers: S246, S482, C151, C152
    #[test]
    fn a_pick_starts_a_tv_that_waits() {
        type Pick = fn(&mut AudioAdapter<MockBackend>);
        let picks: [(&str, bool, Pick); 4] = [
            ("Only This Speaker", true, |adapter| {
                adapter.only_this_speaker(&cc(CAST_KITCHEN));
            }),
            ("a preset", true, |adapter| {
                Backend::recall_preset(adapter, "preset:1");
            }),
            ("its zone", false, |adapter| adapter.toggle_zone("zone:1")),
            ("Only This Speaker with the stream off", true, |adapter| {
                adapter.set_running(false);
                assert!(speaker_of(adapter, &cc(CAST_KITCHEN)).waiting.is_some());
                adapter.only_this_speaker(&cc(CAST_KITCHEN));
            }),
        ];
        let said = || "active input false, standby true, no app".to_owned();
        let mut left_waiting = Vec::new();
        for found in [LaunchError::InUse(said()), LaunchError::Standby(said())] {
            for (picked_with, beside, pick) in picks {
                let (mut adapter, fake) = cast_adapter();
                let members = [cc(CAST_KITCHEN), key(SPEAKERS)];
                adapter.restore(Settings {
                    speaker_zones: vec![zone(members.to_vec())],
                    speaker_presets: vec![saved_preset(&members.map(|key| (key, None)))],
                    ..Settings::default()
                });
                adapter.poll();
                adapter.set_speaker_enabled(&key(HEADPHONES), true);
                adapter.set_speaker_enabled(&key(SPEAKERS), beside);
                adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
                adapter.poll();
                fake.report(HostEvent::Ended {
                    attempt: AttemptId(1),
                    device: cast_device(CAST_KITCHEN),
                    end: SessionEnd::Failed(CastSessionError::Launch(found.clone())),
                });
                adapter.poll();
                adapter.poll();
                let waiting = |adapter: &AudioAdapter<MockBackend>| {
                    speaker_of(adapter, &cc(CAST_KITCHEN)).waiting
                };
                let told = format!("{picked_with}, {found}");
                assert!(waiting(&adapter).is_some(), "{told}");

                pick(&mut adapter);
                poll_until_cast_starts(&mut adapter, &fake, 2);
                if fake.state().clicked != [true, true] || waiting(&adapter).is_some() {
                    left_waiting.push(told.clone());
                }
                assert!(adapter.snapshot().running, "{told}");
            }
        }
        assert_eq!(left_waiting, Vec::<String>::new());
    }

    /// As on the Mac: the speakers leave the list, the one that was on goes
    /// off with a notice until AudioSync starts again, and what was said
    /// about the others goes.
    #[test]
    fn a_cast_sender_that_stops_turns_its_speaker_off_with_a_notice() {
        let (mut adapter, fake) = cast_adapter();
        adapter.set_speaker_enabled(&cc(CAST_LIVING), true);
        fake.report(HostEvent::Ended {
            attempt: AttemptId(1),
            device: cast_device(CAST_LIVING),
            end: SessionEnd::TakenOver,
        });
        adapter.poll();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        adapter.poll();
        assert_eq!(messages(&adapter).len(), 1, "{:?}", messages(&adapter));

        fake.state().sender_failed = true;
        adapter.poll();
        adapter.poll();
        let state = adapter.snapshot();
        assert!(state.speaker(&cc(CAST_KITCHEN)).is_none());
        assert!(state.speaker(&cc(CAST_LIVING)).is_none());
        assert_eq!(state.cast_list, CastList::Failed);
        let stopped = NoticeMessage::CastSenderStopped {
            speaker: "Kitchen".to_owned(),
        };
        assert_eq!(messages(&adapter), [stopped]);

        let (mut adapter, fake) = cast_adapter();
        fake.state().sender_failed = true;
        adapter.poll();
        assert_eq!(adapter.snapshot().cast_list, CastList::Failed);
        assert_eq!(messages(&adapter), []);
    }

    // covers: C18
    #[test]
    fn removing_a_cast_address_clears_the_notice_of_its_speaker() {
        let (mut adapter, fake) = cast_adapter();
        adapter.restore(Settings {
            cast_addresses: vec!["192.0.2.20".to_owned()],
            cast_found_ids: BTreeMap::from([("192.0.2.20".to_owned(), CAST_KITCHEN.to_owned())]),
            ..Settings::default()
        });
        adapter.poll();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        fake.report(cast_ended(1, SessionEnd::TakenOver));
        adapter.poll();
        let kitchen = NoticeSubject::Cast(CAST_KITCHEN.to_owned());
        assert!(
            adapter
                .notices
                .iter()
                .any(|(subject, _)| *subject == kitchen)
        );

        adapter.remove_cast_address(&cc(CAST_KITCHEN));
        assert!(
            !adapter
                .notices
                .iter()
                .any(|(subject, _)| *subject == kitchen)
        );
    }

    // covers: C18
    #[test]
    fn an_address_whose_saved_id_a_browse_lists_elsewhere_can_be_removed_with_its_id() {
        let (mut adapter, _fake) = cast_adapter();
        adapter.restore(Settings {
            cast_addresses: vec!["192.0.2.20".to_owned()],
            cast_found_ids: BTreeMap::from([("192.0.2.20".to_owned(), CAST_KITCHEN.to_owned())]),
            ..Settings::default()
        });
        adapter.poll();
        let state = adapter.snapshot();
        let kitchen = state
            .speakers
            .iter()
            .filter(|row| row.id == cc(CAST_KITCHEN));
        assert_eq!(kitchen.count(), 1);

        adapter.remove_cast_address(&cc(CAST_KITCHEN));
        let saved = adapter.current_settings();
        assert!(saved.cast_addresses.is_empty() && saved.cast_found_ids.is_empty());
        assert!(adapter.snapshot().speaker(&cc(CAST_KITCHEN)).is_some());
    }

    // covers: S286
    #[test]
    fn an_address_added_cast_zone_member_keeps_its_announced_name_once_it_leaves_the_list() {
        let dir = test_dir("adapter-cast-zone-name");
        let path = dir.join(settings::FILE_NAME);
        let (mut adapter, fake) = cast_launch(&path, &[], false);
        adapter.set_cast_probe(|_| true);
        assert_eq!(adapter.add_cast_address("192.0.2.31"), Ok(()));
        fake.announce_at(
            DEN,
            "Living TV",
            DEVICE_PORT,
            std::net::Ipv4Addr::new(192, 0, 2, 31),
        );
        adapter.poll();
        adapter.new_zone_with(&cc(DEN), "Lounge");
        adapter.poll();
        fake.withdraw(DEN, "Living TV");
        adapter.poll();
        assert_eq!(adapter.zones.member_name(&cc(DEN)), Some("Living TV"));
        assert_eq!(speaker_of(&adapter, &cc(DEN)).name, "Living TV");
        assert!(adapter.save_settings());

        let (mut adapter, _fake) = cast_launch(&path, &[], false);
        adapter.poll();
        assert_eq!(adapter.zones.member_name(&cc(DEN)), Some("Living TV"));
        assert_eq!(speaker_of(&adapter, &cc(DEN)).name, "Living TV");
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S286
    #[test]
    fn a_cast_speaker_listed_under_its_address_that_leaves_its_zone_is_named_alike_in_row_notices_and_renames()
     {
        let dir = test_dir("adapter-cast-zone-left-name");
        let path = dir.join(settings::FILE_NAME);
        let (mut adapter, fake) = cast_launch(&path, &[], false);
        adapter.set_cast_probe(|_| true);
        assert_eq!(adapter.add_cast_address("192.0.2.31"), Ok(()));
        fake.announce_at(
            DEN,
            "Living TV",
            DEVICE_PORT,
            std::net::Ipv4Addr::new(192, 0, 2, 31),
        );
        fake.announce(CAST_KITCHEN, "Kitchen", DEVICE_PORT);
        adapter.poll();
        adapter.new_zone_with(&cc(DEN), "Lounge");
        adapter.poll();
        fake.withdraw(DEN, "Living TV");
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        adapter.poll();
        adapter.remove_from_zone(&cc(DEN));
        adapter.poll();
        assert_eq!(speaker_of(&adapter, &cc(DEN)).name, "192.0.2.31");
        adapter.set_speaker_enabled(&cc(DEN), true);
        assert!(
            messages(&adapter).contains(&cast_cant_play("192.0.2.31", UiCastProblem::Busy)),
            "{:?}",
            messages(&adapter)
        );
        adapter.rename_speaker(&cc(DEN), "Den");
        adapter.rename_speaker(&cc(DEN), "192.0.2.31");
        assert!(
            !adapter
                .current_settings()
                .speaker_names
                .contains_key(&cc(DEN)),
            "typing the name its row shows clears the rename"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The UI's ID of a Google Cast speaker.
    fn cc(id: &str) -> String {
        format!("cc:{id}")
    }

    /// The UI's ID of a Google Cast speaker added by address.
    fn cc_address(text: &str) -> String {
        let address = CastAddress::parse(text).expect("an address");
        cc(&address.device_id().to_string())
    }

    // covers: C18
    #[test]
    fn add_by_address_checks_the_address_then_lists_and_keeps_the_speaker() {
        let (mut adapter, _fake) = cast_adapter();
        adapter.set_cast_probe(|address| !address.host().ends_with(".invalid"));
        assert!(adapter.snapshot().cast_by_address);
        assert_eq!(
            adapter.add_cast_address("not an address"),
            Err(CastAddressError::Invalid)
        );
        assert_eq!(
            adapter.add_cast_address("speaker.invalid"),
            Err(CastAddressError::NotFound)
        );
        assert!(adapter.current_settings().cast_addresses.is_empty());

        assert_eq!(adapter.add_cast_address(" 192.0.2.20 "), Ok(()));
        let id = cc_address("192.0.2.20");
        let row = speaker_of(&adapter, &id);
        assert_eq!(row.name, "192.0.2.20");
        assert_eq!(row.kind, SpeakerKind::Cast);
        assert!(row.cast.as_ref().is_some_and(|cast| cast.added_by_address));
        let kitchen = speaker_of(&adapter, &cc(CAST_KITCHEN));
        assert!(
            !kitchen
                .cast
                .as_ref()
                .is_some_and(|cast| cast.added_by_address)
        );
        assert_eq!(adapter.current_settings().cast_addresses, ["192.0.2.20"]);

        adapter.remove_cast_address(&cc(CAST_KITCHEN));
        assert!(
            adapter.snapshot().speaker(&cc(CAST_KITCHEN)).is_some(),
            "not added"
        );
        adapter.remove_cast_address(&id);
        assert!(adapter.snapshot().speaker(&id).is_none());
        assert!(adapter.current_settings().cast_addresses.is_empty());
    }

    // covers: S394
    #[test]
    fn checking_an_address_leaves_the_wait_to_the_caller() {
        let (mut adapter, _fake) = cast_adapter();
        adapter.set_cast_probe(|_| panic!("probed on the calling thread"));
        let check = adapter.check_cast_address("192.0.2.20").expect("taken");
        assert_eq!(check.address.text(), "192.0.2.20");
        assert_eq!(
            adapter.add_checked_cast_address(check.address.clone(), false),
            Err(CastAddressError::NotFound)
        );
        assert!(
            adapter
                .snapshot()
                .speaker(&cc_address("192.0.2.20"))
                .is_none()
        );
        assert!(adapter.current_settings().cast_addresses.is_empty());
        assert_eq!(
            adapter.add_checked_cast_address(check.address, true),
            Ok(())
        );
        assert_eq!(adapter.current_settings().cast_addresses, ["192.0.2.20"]);
    }

    // covers: S394
    #[test]
    fn without_a_cast_sender_add_by_address_is_off() {
        let adapter = AudioAdapter::new(launch_audio(), || "09.41".to_owned(), DebugLog::default());
        assert!(!adapter.snapshot().cast_by_address);
    }

    // covers: S393, S394
    #[test]
    fn without_a_cast_host_the_list_says_the_search_failed_and_add_by_address_finds_nothing() {
        let mut adapter =
            AudioAdapter::new(launch_audio(), || "09.41".to_owned(), DebugLog::default());
        adapter.set_cast_probe(|_| true);
        adapter.poll();
        assert_eq!(adapter.snapshot().cast_list, CastList::Failed);
        assert_eq!(
            adapter.add_cast_address("192.0.2.20"),
            Err(CastAddressError::NotFound)
        );
        assert!(adapter.current_settings().cast_addresses.is_empty());
    }

    // covers: C18
    #[test]
    fn speakers_added_by_address_come_back_at_the_next_launch() {
        let dir = test_dir("adapter-settings-cast-address");
        let path = dir.join(settings::FILE_NAME);
        let with_cast = || {
            let mut audio = launch_audio();
            audio.set_cast(FakeCast::default().link());
            audio
        };
        let mut adapter = launch(with_cast(), &path);
        adapter.set_cast_probe(|_| true);
        assert_eq!(adapter.add_cast_address("192.0.2.20:8010"), Ok(()));
        adapter.poll();

        let adapter = launch(with_cast(), &path);
        let row = speaker_of(&adapter, &cc_address("192.0.2.20:8010"));
        assert_eq!(row.name, "192.0.2.20:8010");
        assert!(row.cast.as_ref().is_some_and(|cast| cast.added_by_address));
    }

    // covers: S245
    #[test]
    fn removing_a_speaker_added_by_address_takes_it_out_of_its_zone() {
        let (mut adapter, _fake) = cast_adapter();
        let id = cc_address("192.0.2.20");
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![key(SPEAKERS), id.clone()])],
            ..Settings::default()
        });
        adapter.set_cast_probe(|_| true);
        assert_eq!(adapter.add_cast_address("192.0.2.20"), Ok(()));
        adapter.remove_cast_address(&id);
        assert_eq!(
            adapter.current_settings().speaker_zones[0].members,
            [key(SPEAKERS)]
        );
    }

    // covers: S245
    #[test]
    fn a_hidden_device_a_browse_found_keeps_its_zone_when_its_address_is_removed() {
        let (mut adapter, fake) = cast_adapter();
        let den = "00112233445566778899aabbccddeeff";
        fake.announce_at(
            den,
            "Den",
            DEVICE_PORT,
            std::net::Ipv4Addr::new(192, 0, 2, 31),
        );
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![key(SPEAKERS), cc(den)])],
            ..Settings::default()
        });
        adapter.poll();
        adapter.set_cast_probe(|_| true);
        assert_eq!(adapter.add_cast_address("192.0.2.31"), Ok(()));
        adapter.hide_speaker(&cc(den), "Google Cast");
        adapter.remove_cast_address(&cc(den));
        assert_eq!(
            adapter.current_settings().speaker_zones[0].members,
            [key(SPEAKERS), cc(den)]
        );
    }

    fn hidden_cast(key: &str, name: &str) -> SavedHidden {
        SavedHidden {
            key: key.to_owned(),
            name: name.to_owned(),
            kind: "Google Cast".to_owned(),
        }
    }

    /// Adds 192.0.2.31 by address, then lets a browse find Den there.
    fn browse_finds_den(adapter: &mut AudioAdapter<MockBackend>, fake: &FakeCast) {
        adapter.set_cast_probe(|_| true);
        assert_eq!(adapter.add_cast_address("192.0.2.31"), Ok(()));
        adapter.poll();
        fake.announce_at(
            DEN,
            "Den",
            DEVICE_PORT,
            std::net::Ipv4Addr::new(192, 0, 2, 31),
        );
        adapter.poll();
    }

    const DEN: &str = "00112233445566778899aabbccddeeff";

    // covers: S341
    #[test]
    fn a_speaker_added_by_address_that_a_browse_finds_keeps_its_zone_presets_name_and_hidden_mark()
    {
        let (mut adapter, fake) = cast_adapter();
        let address = cc_address("192.0.2.31");
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![key(SPEAKERS), address.clone()])],
            speaker_presets: vec![saved_preset(&[
                (key(SPEAKERS), None),
                (address.clone(), Some(40.0)),
            ])],
            speaker_names: BTreeMap::from([(address.clone(), "Study".to_owned())]),
            hidden_speakers: vec![hidden_cast(&address, "Study")],
            ..Settings::default()
        });
        browse_finds_den(&mut adapter, &fake);

        let saved = adapter.current_settings();
        assert_eq!(saved.speaker_zones[0].members, [key(SPEAKERS), cc(DEN)]);
        let preset: Vec<(String, Option<f64>)> = saved.speaker_presets[0]
            .members
            .iter()
            .map(|member| (member.key.clone(), member.volume))
            .collect();
        assert_eq!(preset, [(key(SPEAKERS), None), (cc(DEN), Some(40.0))]);
        assert_eq!(
            saved.speaker_names,
            BTreeMap::from([(cc(DEN), "Study".to_owned())])
        );
        assert_eq!(saved.hidden_speakers, [hidden_cast(&cc(DEN), "Study")]);
    }

    // covers: S341
    #[test]
    fn a_found_speaker_that_the_browse_loses_keeps_its_name_zone_and_hidden_mark() {
        let (mut adapter, fake) = cast_adapter();
        let address = cc_address("192.0.2.31");
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![key(SPEAKERS), address.clone()])],
            speaker_names: BTreeMap::from([(address.clone(), "Study".to_owned())]),
            ..Settings::default()
        });
        browse_finds_den(&mut adapter, &fake);
        fake.withdraw(DEN, "Den");
        adapter.poll();

        let state = adapter.snapshot();
        assert!(state.speaker(&address).is_none());
        assert_eq!(
            state.speaker(&cc(DEN)).map(|row| row.name.as_str()),
            Some("Study")
        );
        assert_eq!(
            adapter.current_settings().speaker_zones[0].members,
            [key(SPEAKERS), cc(DEN)]
        );

        adapter.hide_speaker(&cc(DEN), "Google Cast");
        let state = adapter.snapshot();
        assert!(state.speaker(&cc(DEN)).is_none() && state.speaker(&address).is_none());
    }

    /// As on the Mac, a takeover moves with the speaker to the ID a browse
    /// found it under.
    // covers: S246, C18
    #[test]
    fn a_takeover_moves_to_the_id_a_browse_found() {
        let (mut adapter, _fake) = cast_adapter();
        let address = cc_address("192.0.2.31");
        let from = &address["cc:".len()..];
        adapter.taken_over_cast.insert(from.to_owned());
        adapter.handle(BackendEvent::CastIdentified {
            from: from.to_owned(),
            to: DEN.to_owned(),
        });
        assert!(adapter.cast_taken_over(DEN));
        assert!(!adapter.cast_taken_over(from));
    }

    /// As on the Mac, what was said about a device added by address goes with
    /// it to the ID a browse found it under, so its sound clears it.
    // covers: S341, C18
    #[test]
    fn a_cast_notice_moves_to_the_id_a_browse_found_and_goes_once_it_plays() {
        let (mut adapter, _fake) = cast_adapter();
        let address = cc_address("192.0.2.31");
        let from = &address["cc:".len()..];
        adapter.handle(BackendEvent::CastFailed {
            id: from.to_owned(),
            problem: CastProblem::NotResponding,
        });
        assert_eq!(messages(&adapter).len(), 1);
        adapter.handle(BackendEvent::CastIdentified {
            from: from.to_owned(),
            to: DEN.to_owned(),
        });
        adapter.handle(BackendEvent::CastPlaying { id: DEN.to_owned() });
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
    }

    // covers: S341
    #[test]
    fn identifying_a_speaker_again_writes_no_settings() {
        let (mut adapter, fake) = cast_adapter();
        let address = cc_address("192.0.2.31");
        adapter.restore(Settings {
            speaker_names: BTreeMap::from([(address.clone(), "Study".to_owned())]),
            ..Settings::default()
        });
        browse_finds_den(&mut adapter, &fake);
        adapter.must_save = false;
        adapter.handle(BackendEvent::CastIdentified {
            from: address["cc:".len()..].to_owned(),
            to: DEN.to_owned(),
        });
        assert!(!adapter.must_save);
    }

    // covers: S341
    #[test]
    fn where_the_id_a_browse_found_has_a_zone_name_or_hidden_mark_its_own_wins() {
        let (mut adapter, fake) = cast_adapter();
        let address = cc_address("192.0.2.31");
        let upstairs = SavedZone {
            id: "zone:2".to_owned(),
            name: "Upstairs".to_owned(),
            ..zone(vec![cc(DEN), cc(CAST_LIVING)])
        };
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![key(SPEAKERS), address.clone()]), upstairs],
            speaker_names: BTreeMap::from([
                (address.clone(), "Study".to_owned()),
                (cc(DEN), "Den TV".to_owned()),
            ]),
            hidden_speakers: vec![
                hidden_cast(&address, "Study"),
                hidden_cast(&cc(DEN), "Den TV"),
            ],
            ..Settings::default()
        });
        browse_finds_den(&mut adapter, &fake);

        let saved = adapter.current_settings();
        assert_eq!(saved.speaker_zones[0].members, [key(SPEAKERS)]);
        assert_eq!(saved.speaker_zones[1].members, [cc(DEN), cc(CAST_LIVING)]);
        assert_eq!(
            saved.speaker_names,
            BTreeMap::from([(cc(DEN), "Den TV".to_owned())])
        );
        assert_eq!(saved.hidden_speakers, [hidden_cast(&cc(DEN), "Den TV")]);
    }

    // covers: S246
    #[test]
    fn only_this_speaker_on_an_offline_cast_row_changes_nothing() {
        let (mut adapter, _fake) = cast_adapter();
        let id = cc_address("192.0.2.20");
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![key(SPEAKERS), id.clone()])],
            ..Settings::default()
        });
        adapter.set_cast_probe(|_| true);
        assert_eq!(adapter.add_cast_address("192.0.2.20"), Ok(()));
        adapter.set_speaker_enabled(&key(SPEAKERS), true);
        adapter.poll();

        adapter.only_this_speaker(&id);
        assert!(enabled(&adapter, SPEAKERS), "the others stay on");
        assert!(
            !speaker_of(&adapter, &id).enabled,
            "the offline row stays off"
        );
    }

    // covers: S246
    #[test]
    fn a_zone_click_passes_over_an_offline_cast_member() {
        let (mut adapter, _fake) = cast_adapter();
        let id = cc_address("192.0.2.20");
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![id.clone(), cc(CAST_KITCHEN)])],
            ..Settings::default()
        });
        adapter.set_cast_probe(|_| true);
        assert_eq!(adapter.add_cast_address("192.0.2.20"), Ok(()));
        adapter.poll();

        adapter.toggle_zone("zone:1");
        let state = adapter.snapshot();
        assert!(!state.speaker(&id).unwrap().enabled, "it can't start now");
        assert!(state.speaker(&cc(CAST_KITCHEN)).unwrap().enabled);
    }

    // covers: S246, S252
    #[test]
    fn a_recall_leaves_an_offline_cast_member_off_as_offline() {
        let (mut adapter, _fake) = cast_adapter();
        let id = cc_address("192.0.2.20");
        adapter.restore(Settings {
            speaker_presets: vec![saved_preset(&[(key(SPEAKERS), None), (id.clone(), None)])],
            ..Settings::default()
        });
        adapter.set_cast_probe(|_| true);
        assert_eq!(adapter.add_cast_address("192.0.2.20"), Ok(()));
        adapter.poll();

        adapter.recall_preset("preset:1");
        assert!(!speaker_of(&adapter, &id).enabled);
        assert_eq!(
            preset_notices(&adapter),
            [left_off_notice(
                "Evening",
                &[("192.0.2.20", PresetLeftOff::Offline)]
            )]
        );
    }

    // covers: S348
    #[test]
    fn a_phone_volume_for_an_off_airplay_speaker_or_at_its_rows_number_is_sent() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        let id = ap(&kitchen);
        let from_phone = |adapter: &mut AudioAdapter<MockBackend>, volume: f64| {
            let command = audiosync_remote::Command::Speaker {
                id: id.clone(),
                change: audiosync_remote::SpeakerChange {
                    volume: Some(volume),
                    ..Default::default()
                },
            };
            let actions = crate::remote::actions(&command, &adapter.snapshot(), |_| true);
            assert_eq!(
                actions,
                Ok(vec![crate::remote::Action::Volume {
                    id: id.clone(),
                    volume
                }])
            );
            adapter.set_speaker_volume(&id, volume);
        };
        let sent_db = |calls: Vec<Call>| -> Vec<f64> {
            use audiosync_airplay::volume::Volume;
            calls
                .into_iter()
                .filter_map(|call| match call {
                    Call::Add {
                        volume: Volume::Db(db),
                        ..
                    }
                    | Call::Volume(_, Volume::Db(db)) => Some(db),
                    _ => None,
                })
                .collect()
        };
        adapter.set_master_volume(70.0);
        from_phone(&mut adapter, 40.0);
        assert_eq!(speaker_of(&adapter, &id).volume, 40.0, "kept while off");
        fake.take_calls();
        adapter.set_speaker_enabled(&id, true);
        let sent = sent_db(fake.take_calls());
        assert!(
            matches!(sent[..], [db] if (db + 18.0).abs() < 1e-9),
            "level 40 at switch-on: {sent:?}"
        );

        adapter.set_master_volume(66.0);
        assert_eq!(
            speaker_of(&adapter, &id).volume,
            40.0,
            "the master leaves the row"
        );
        fake.take_calls();
        from_phone(&mut adapter, 37.0);
        let sent = sent_db(fake.take_calls());
        assert!(
            matches!(sent[..], [db] if (db + 18.9).abs() < 1e-9),
            "level 37 exactly: {sent:?}"
        );
    }

    // covers: C105, S348
    #[test]
    fn a_web_remote_volume_for_an_idle_cast_speaker_is_set_at_its_first_status() {
        let (mut adapter, fake) = cast_adapter();
        let command = audiosync_remote::Command::Speaker {
            id: cc(CAST_KITCHEN),
            change: audiosync_remote::SpeakerChange {
                volume: Some(30.0),
                ..Default::default()
            },
        };
        let actions = crate::remote::actions(&command, &adapter.snapshot(), |_| true);
        assert_eq!(
            actions,
            Ok(vec![crate::remote::Action::Volume {
                id: cc(CAST_KITCHEN),
                volume: 30.0
            }])
        );
        adapter.set_speaker_volume(&cc(CAST_KITCHEN), 30.0);
        assert_eq!(speaker_of(&adapter, &cc(CAST_KITCHEN)).volume, 30.0);

        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        cast_first_status(&mut adapter, &fake, 0.8);
        assert_eq!(fake.state().volumes, [0.3]);
        assert_eq!(speaker_of(&adapter, &cc(CAST_KITCHEN)).volume, 30.0);
    }

    // covers: C105, S252
    #[test]
    fn a_recalled_cast_volume_is_set_at_the_speakers_first_status() {
        let (mut adapter, fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_zones: vec![zone(Vec::new())],
            speaker_presets: vec![saved_preset(&[(cc(CAST_KITCHEN), Some(30.0))])],
            ..Settings::default()
        });
        adapter.recall_preset("preset:1");
        assert_eq!(speaker_of(&adapter, &cc(CAST_KITCHEN)).volume, 30.0);

        cast_first_status(&mut adapter, &fake, 0.8);
        let level = *fake.state().volumes.last().expect("a Cast volume");
        assert!((level - 0.3).abs() < 1e-9, "{level}");
        assert_eq!(speaker_of(&adapter, &cc(CAST_KITCHEN)).volume, 30.0);
    }

    // covers: S252
    #[test]
    fn a_recall_gives_a_muted_cast_speaker_its_level_and_keeps_the_mute() {
        let reports = |adapter: &mut AudioAdapter<MockBackend>, fake: &FakeCast, level, muted| {
            fake.report(HostEvent::Session {
                attempt: AttemptId(1),
                device: cast_device(CAST_KITCHEN),
                event: SessionEvent::Volume(
                    audiosync_cast::status::DeviceVolume {
                        level,
                        has_level: true,
                        muted,
                        ..Default::default()
                    },
                    false,
                ),
            });
            adapter.poll();
        };
        for (case, on_before, ours) in [
            ("on the device", true, false),
            ("on the device while it was off", false, false),
            ("in AudioSync", true, true),
        ] {
            let (mut adapter, fake) = cast_adapter();
            adapter.restore(Settings {
                speaker_zones: vec![zone(Vec::new())],
                speaker_presets: vec![saved_preset(&[(cc(CAST_KITCHEN), Some(30.0))])],
                ..Settings::default()
            });
            if on_before {
                adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
                reports(&mut adapter, &fake, 0.8, !ours);
            }
            if ours {
                adapter.set_speaker_muted(&cc(CAST_KITCHEN), true);
            }
            adapter.recall_preset("preset:1");
            if !on_before {
                reports(&mut adapter, &fake, 0.8, true);
            }
            let level = *fake.state().volumes.last().expect("a Cast volume");
            assert!((level - 0.3).abs() < 1e-9, "muted {case}: {level}");
            reports(&mut adapter, &fake, 0.3, true);
            let row = speaker_of(&adapter, &cc(CAST_KITCHEN));
            assert_eq!(row.volume, 30.0, "muted {case}");
            assert!(row.cast.unwrap().muted, "muted {case}: stays muted");
            let unmutes = fake.state().mutes.contains(&false);
            assert!(!unmutes, "muted {case}: no unmute is sent");
        }
    }

    // covers: S251
    #[test]
    fn a_preset_skips_the_volume_of_a_cast_speaker_that_never_reported_one() {
        let (mut adapter, fake) = cast_adapter();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        let kitchen = |adapter: &AudioAdapter<MockBackend>| {
            let preset = adapter.capture_preset("preset:1", "Evening").unwrap();
            preset
                .members
                .iter()
                .find(|m| m.key == cc(CAST_KITCHEN))
                .unwrap()
                .volume
        };
        assert_eq!(kitchen(&adapter), None, "no status reported a level yet");

        cast_first_status(&mut adapter, &fake, 0.8);
        assert!(kitchen(&adapter).is_some());
    }

    // covers: S251, S415
    #[test]
    fn a_cast_own_level_above_100_is_saved_and_recalled_whole() {
        let (mut adapter, fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![cc(CAST_KITCHEN)])],
            speaker_presets: vec![saved_preset(&[(cc(CAST_KITCHEN), Some(125.0))])],
            ..Settings::default()
        });
        adapter.poll();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        cast_first_status(&mut adapter, &fake, 0.4);
        let last = |fake: &FakeCast| *fake.state().volumes.last().expect("a Cast volume");
        // The row at 100 in a zone at 80: own 1.25.
        adapter.set_speaker_volume(&cc(CAST_KITCHEN), 100.0);
        assert!((last(&fake) - 1.0).abs() < 1e-9, "{}", last(&fake));
        let preset = adapter.capture_preset("preset:2", "Loud").unwrap();
        let volume = preset
            .members
            .iter()
            .find(|member| member.key == cc(CAST_KITCHEN))
            .and_then(|member| member.volume)
            .expect("saved");
        assert!((volume - 125.0).abs() < 1e-9, "saved {volume}");

        // Own 1.25 × zone 0.45.
        adapter.recall_preset("preset:1");
        assert!((last(&fake) - 0.5625).abs() < 1e-9, "{}", last(&fake));
    }

    fn cast_first_status(adapter: &mut AudioAdapter<MockBackend>, fake: &FakeCast, level: f64) {
        fake.report(HostEvent::Session {
            attempt: AttemptId(1),
            device: cast_device(CAST_KITCHEN),
            event: SessionEvent::Volume(
                audiosync_cast::status::DeviceVolume {
                    level,
                    has_level: true,
                    ..Default::default()
                },
                false,
            ),
        });
        adapter.poll();
    }

    fn cast_ended(attempt: u64, end: SessionEnd) -> HostEvent {
        HostEvent::Ended {
            attempt: AttemptId(attempt),
            device: cast_device(CAST_KITCHEN),
            end,
        }
    }

    fn cast_cant_play(speaker: &str, problem: UiCastProblem) -> NoticeMessage {
        NoticeMessage::CastCantPlay {
            speaker: speaker.to_owned(),
            problem,
        }
    }

    // covers: S394
    #[test]
    fn cast_speakers_are_connected_speakers_of_their_own_kind() {
        let (adapter, _) = cast_adapter();
        let state = adapter.snapshot();
        let row = state.speaker(&cc(CAST_KITCHEN)).expect("Kitchen is listed");
        assert_eq!(row.kind, SpeakerKind::Cast);
        assert_eq!(row.delay_ms, Some(0.0), "the offset the user sets");
        assert_eq!(
            row.cast.as_ref().map(|cast| cast.state),
            Some(CastState::Idle)
        );
        assert!(!row.enabled);
        let (this_pc, connected) = state.layout();
        assert!(this_pc.is_empty());
        let names: Vec<&str> = connected.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Headphones", "Kitchen", "Living Room", "Speakers"]);
        assert_eq!(state.cast_list, CastList::Quiet);
    }

    // covers: S149
    #[test]
    fn an_airplay_rows_id_is_ap_and_its_receiver_id() {
        let (adapter, _, kitchen, _) = airplay_adapter();
        let state = adapter.snapshot();
        let row = state.speaker("ap:02005E005301").expect("Kitchen is listed");
        assert_eq!(row.name, "Kitchen");
        assert_eq!(
            SpeakerKey::parse(&row.id),
            Some(SpeakerKey::AirPlay(id_of(&kitchen)))
        );
        assert_eq!(airplay_key(&id_of(&kitchen)), row.id);
        let pair = SpeakerKey::parse("ap:pair:5f0c").expect("a stereo pair");
        assert_eq!(pair, SpeakerKey::AirPlay("pair:5f0c".to_owned()));
        assert_eq!(pair.to_string(), "ap:pair:5f0c");
    }

    // covers: S243
    #[test]
    fn a_cast_rows_id_is_the_cores_cast_key() {
        let (adapter, _) = cast_adapter();
        let state = adapter.snapshot();
        let row = state.speaker(&cc(CAST_KITCHEN)).expect("Kitchen is listed");
        assert_eq!(
            SpeakerKey::parse(&row.id),
            Some(SpeakerKey::Cast(CAST_KITCHEN.to_owned()))
        );
        assert_eq!(cast_key(CAST_KITCHEN), row.id);
        assert_eq!(cast_id(&row.id), Some(CAST_KITCHEN));
        assert_eq!(cast_id(&speaker_key(CAST_KITCHEN)), None);
    }

    // covers: S393, S396
    #[test]
    fn the_cast_list_says_it_searches_then_that_none_was_found() {
        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        let fake = FakeCast::default();
        audio.set_cast(fake.link());
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        adapter.poll();
        assert_eq!(adapter.snapshot().cast_list, CastList::Searching);
        for _ in 0..NONE_FOUND_POLLS {
            adapter.poll();
        }
        assert_eq!(adapter.snapshot().cast_list, CastList::NoneFound);
        fake.announce(CAST_KITCHEN, "Kitchen", DEVICE_PORT);
        assert!(adapter.poll());
        assert_eq!(adapter.snapshot().cast_list, CastList::Quiet);
    }

    /// Speakers left asleep with the PC need their own time to be found
    /// again, as on the Mac.
    // covers: S396 (a wake restarts the 20 s)
    #[test]
    fn a_wake_restarts_the_20_seconds_before_the_none_found_notes() {
        use crate::audio::controller::PowerNotice;
        fn sleep_and_wake(adapter: &mut AudioAdapter<MockBackend>) {
            adapter.audio.notify_power(PowerNotice::Suspend);
            adapter.poll();
            adapter.audio.notify_power(PowerNotice::Resume);
            adapter.poll();
        }

        let fake = FakeAirPlay::new();
        let mut adapter =
            adapter_starting_airplay(vec![Some(StartedSender::browsing(fake.link(), None))]);
        poll_times(&mut adapter, POLLS_IN_20_S);
        assert!(none_found_hint(&adapter));
        sleep_and_wake(&mut adapter);
        assert!(!none_found_hint(&adapter), "not right after the wake");
        assert!(adapter.snapshot().airplay_searching, "searching again");
        poll_times(&mut adapter, POLLS_IN_20_S - 1);
        assert!(none_found_hint(&adapter), "20 s after the wake");

        let mut audio = MockBackend::empty();
        audio.connect_output(SPEAKERS, "Speakers");
        let fake = FakeCast::default();
        audio.set_cast(fake.link());
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        poll_times(&mut adapter, NONE_FOUND_POLLS);
        assert_eq!(adapter.snapshot().cast_list, CastList::NoneFound);
        sleep_and_wake(&mut adapter);
        assert_eq!(adapter.snapshot().cast_list, CastList::Searching);
        poll_times(&mut adapter, NONE_FOUND_POLLS - 1);
        assert_eq!(adapter.snapshot().cast_list, CastList::NoneFound);
    }

    // covers: S393
    #[test]
    fn the_cast_list_says_the_search_failed_unless_a_speaker_added_by_address_or_in_a_session_is_listed()
     {
        let (mut adapter, fake) = cast_adapter();
        fake.state().discovery_stopped = true;
        adapter.poll();
        assert_eq!(
            adapter.snapshot().cast_list,
            CastList::Failed,
            "browsed rows outlive a dead browser"
        );
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        adapter.poll();
        assert_eq!(
            adapter.snapshot().cast_list,
            CastList::Quiet,
            "in a session"
        );

        let (mut adapter, fake) = cast_adapter();
        adapter.set_cast_probe(|_| true);
        assert_eq!(adapter.add_cast_address("192.0.2.31"), Ok(()));
        fake.state().discovery_stopped = true;
        adapter.poll();
        assert_eq!(
            adapter.snapshot().cast_list,
            CastList::Quiet,
            "added by address"
        );
    }

    // covers: S394, S401 (the amount counts the AirPlay speaker's own receiver offset)
    #[test]
    fn airplay_speakers_at_the_sender_delay_limit_say_they_play_ahead_of_the_cast_speaker() {
        let (mut adapter, _airplay, kitchen, _) = airplay_adapter();
        let cast = FakeCast::default();
        cast.announce(CAST_LIVING, "Living Room", DEVICE_PORT);
        adapter.audio.set_cast(cast.link());
        adapter.poll();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        adapter.set_speaker_enabled(&cc(CAST_LIVING), true);
        adapter.audio.set_airplay_delay(&id_of(&kitchen), 3250.0);
        adapter.set_speaker_delay(&cc(CAST_LIVING), 15_000.0);
        adapter.poll();
        assert!(
            messages(&adapter).is_empty(),
            "13.25 s more is within reach"
        );
        // L is 1.75 s: 20 s asks 18.25 s on top of Kitchen's own 3.25 s,
        // 1.5 s past the sender's 20 s.
        adapter.set_speaker_delay(&cc(CAST_LIVING), 20_000.0);
        adapter.poll();
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::AirPlayAheadOfCast {
                speaker: "Living Room".to_owned(),
                tenths: 15,
            }]
        );
        adapter.poll();
        assert_eq!(messages(&adapter).len(), 1, "posted once");
        adapter.set_speaker_delay(&cc(CAST_LIVING), 4000.0);
        adapter.poll();
        assert!(messages(&adapter).is_empty(), "cleared once they keep up");
    }

    // covers: S394
    #[test]
    fn the_airplay_ahead_notice_stays_when_the_cast_speaker_starts_playing() {
        let (mut adapter, _airplay, kitchen, _) = airplay_adapter();
        let cast = FakeCast::default();
        cast.announce(CAST_LIVING, "Living Room", DEVICE_PORT);
        adapter.audio.set_cast(cast.link());
        adapter.poll();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        adapter.set_speaker_enabled(&cc(CAST_LIVING), true);
        adapter.audio.set_airplay_delay(&id_of(&kitchen), 3250.0);
        adapter.set_speaker_delay(&cc(CAST_LIVING), 20_000.0);
        adapter.poll();
        let reconnecting = SessionEvent::Recovering(audiosync_cast::error::EndReason::Silent);
        for event in [SessionEvent::Playing, reconnecting, SessionEvent::Playing] {
            cast.report(HostEvent::Session {
                attempt: AttemptId(1),
                device: cast_device(CAST_LIVING),
                event,
            });
            adapter.poll();
            assert_eq!(
                messages(&adapter),
                [NoticeMessage::AirPlayAheadOfCast {
                    speaker: "Living Room".to_owned(),
                    tenths: 15,
                }]
            );
        }
        let row = adapter.snapshot().speaker(&cc(CAST_LIVING)).cloned();
        assert_eq!(row.unwrap().cast.unwrap().state, CastState::Playing);
    }

    // covers: S394
    #[test]
    fn a_cast_speaker_alone_streams_and_shows_where_it_is() {
        let (mut adapter, fake) = cast_adapter();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        let state = adapter.snapshot();
        assert!(state.running, "one Cast speaker is enough");
        let row = state.speaker(&cc(CAST_KITCHEN)).unwrap();
        assert!(row.enabled);
        assert_eq!(row.cast.as_ref().unwrap().state, CastState::Connecting);
        assert_eq!(fake.state().started, [cast_device(CAST_KITCHEN)]);
        assert!(adapter.audio.driver().capture_feeds_cast());

        fake.report(HostEvent::Session {
            attempt: AttemptId(1),
            device: cast_device(CAST_KITCHEN),
            event: SessionEvent::Playing,
        });
        assert!(adapter.poll());
        let row = adapter
            .snapshot()
            .speaker(&cc(CAST_KITCHEN))
            .cloned()
            .unwrap();
        assert_eq!(row.cast.unwrap().state, CastState::Playing);

        adapter.set_speaker_muted(&cc(CAST_KITCHEN), true);
        adapter.resync_speaker(&cc(CAST_KITCHEN));
        adapter.set_speaker_volume(&cc(CAST_KITCHEN), 25.0);
        assert_eq!(fake.state().mutes, [true]);
        assert_eq!(fake.state().resyncs, 1);
        assert_eq!(fake.state().volumes, [0.25]);

        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), false);
        assert!(!adapter.snapshot().running, "nothing is on anymore");
        assert_eq!(fake.state().stops, 1);
    }

    // covers: C99, C101
    #[test]
    fn a_cast_group_is_one_row_that_plays_with_its_own_offset() {
        let (mut adapter, fake) = cast_adapter();
        fake.announce(CAST_ATTIC, "Attic", 32_123);
        adapter.poll();
        let group = |adapter: &AudioAdapter<MockBackend>| {
            let state = adapter.snapshot();
            let row = state
                .speaker(&cc(CAST_ATTIC))
                .expect("Attic is listed")
                .clone();
            assert_eq!(row.kind, SpeakerKind::Cast);
            assert_eq!(row.availability, Availability::Open);
            row
        };
        let members = |row: &Speaker| {
            row.cast
                .as_ref()
                .and_then(|cast| cast.group.as_ref())
                .expect("a group")
                .members
                .clone()
        };
        assert_eq!(members(&group(&adapter)), CastMembers::NotReported);
        assert!(
            adapter
                .snapshot()
                .speaker(&cc(CAST_KITCHEN))
                .is_some_and(|row| row.cast.as_ref().is_some_and(|cast| cast.group.is_none())),
            "a member stays a speaker of its own"
        );

        adapter.set_speaker_delay(&cc(CAST_ATTIC), 180.0);
        assert_eq!(
            fake.state().memory.offset(&cast_device(CAST_ATTIC)),
            Some(std::time::Duration::from_millis(180))
        );
        assert_eq!(fake.state().memory.offset(&cast_device(CAST_KITCHEN)), None);

        adapter.set_speaker_enabled(&cc(CAST_ATTIC), true);
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));
        assert!(group(&adapter).enabled);
        assert_eq!(fake.state().started, [cast_device(CAST_ATTIC)]);

        fake.report(HostEvent::Session {
            attempt: AttemptId(1),
            device: cast_device(CAST_ATTIC),
            event: SessionEvent::Members(vec![GroupMember {
                device_id: CAST_KITCHEN.to_owned(),
                id: Some(cast_device(CAST_KITCHEN)),
                name: None,
            }]),
        });
        adapter.poll();
        assert_eq!(
            members(&group(&adapter)),
            CastMembers::Known(vec!["Kitchen".to_owned()])
        );
        adapter.set_speaker_volume(&cc(CAST_ATTIC), 50.0);
        assert_eq!(fake.state().volumes, [0.5]);
    }

    // covers: S286, S339
    #[test]
    fn a_cast_group_that_goes_off_when_its_session_stops_unlisted_is_named_in_its_notice() {
        let (mut adapter, fake) = cast_adapter();
        fake.announce(CAST_ATTIC, "Attic", 32_123);
        adapter.poll();
        adapter.set_speaker_enabled(&cc(CAST_ATTIC), true);
        fake.withdraw(CAST_ATTIC, "Attic");
        adapter.poll();
        adapter.set_running(false);
        adapter.poll();
        assert!(
            messages(&adapter).contains(&cast_cant_play("Attic", UiCastProblem::NotResponding)),
            "{:?}",
            messages(&adapter)
        );
    }

    // covers: S286, S339
    #[test]
    fn a_cast_group_that_leaves_the_list_along_with_another_speaker_is_named_in_its_notice() {
        let (mut adapter, fake) = cast_adapter();
        fake.announce(CAST_ATTIC, "Attic", 32_123);
        adapter.poll();
        adapter.set_speaker_enabled(&cc(CAST_ATTIC), true);
        adapter.set_running(false);
        adapter.poll();
        fake.withdraw(CAST_LIVING, "Living Room");
        fake.withdraw(CAST_ATTIC, "Attic");
        adapter.poll();
        assert!(
            messages(&adapter).contains(&cast_cant_play("Attic", UiCastProblem::NotResponding)),
            "{:?}",
            messages(&adapter)
        );
    }

    // covers: C2
    #[test]
    fn a_second_cast_speaker_is_refused_with_a_notice() {
        let (mut adapter, _fake) = cast_adapter();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        adapter.set_speaker_enabled(&cc(CAST_LIVING), true);
        assert!(messages(&adapter).contains(&cast_cant_play("Living Room", UiCastProblem::Busy)));
        let state = adapter.snapshot();
        assert!(!state.speaker(&cc(CAST_LIVING)).unwrap().enabled);
        assert!(state.speaker(&cc(CAST_KITCHEN)).unwrap().enabled);
        assert!(state.running);
    }

    fn zone(members: Vec<String>) -> SavedZone {
        SavedZone {
            id: "zone:1".to_owned(),
            name: "Downstairs".to_owned(),
            members,
            volume: 80.0,
            member_names: BTreeMap::new(),
        }
    }

    fn zone_adapter(members: &[&str]) -> AudioAdapter<MockBackend> {
        let mut adapter = AudioAdapter::new(
            reference_audio(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        adapter.restore(Settings {
            speaker_zones: vec![zone(members.iter().map(|id| key(id)).collect())],
            ..Settings::default()
        });
        adapter.poll();
        adapter
    }

    // covers: S255
    #[test]
    fn calibrate_zone_reads_the_zone_now_and_says_why_it_cant_start() {
        let mut adapter = zone_adapter(&["bluetooth", "tv"]);
        turn_on(&mut adapter, "builtin");
        turn_on(&mut adapter, "bluetooth");
        let zone = adapter.zones.get("zone:1").cloned().expect("the zone");
        let scope = adapter.zone_scope(&zone);
        assert_eq!(scope.present, BTreeSet::from([key("bluetooth"), key("tv")]));
        let off: Vec<String> = scope.off.iter().map(Member::key).collect();
        assert_eq!(off, ["local:tv"], "listed, never switched on");
        assert!(!speaker_of(&adapter, &key("tv")).enabled);

        // The mock has no microphone: refused once the zone's plan holds.
        adapter.start_calibrate_zone("zone:1");
        let state = adapter.snapshot().calibrate_all;
        assert_eq!(state.phase, AllPhase::Failed(Failure::NoMicrophone));
        assert_eq!(state.zone.expect("the zone's sheet").name, "Downstairs");

        let mut adapter = zone_adapter(&["tv"]);
        turn_on(&mut adapter, "builtin");
        turn_on(&mut adapter, "bluetooth");
        adapter.start_calibrate_zone("zone:1");
        assert_eq!(
            adapter.snapshot().calibrate_all.phase,
            AllPhase::Failed(Failure::NothingToMeasure),
            "only the reference plays in the zone"
        );
    }

    // covers: S255
    #[test]
    fn the_cards_button_after_a_zone_run_runs_that_zone_again() {
        let mut adapter = zone_adapter(&["bluetooth", "tv"]);
        turn_on(&mut adapter, "builtin");
        turn_on(&mut adapter, "bluetooth");
        adapter.start_calibrate_zone("zone:1");
        let endings = adapter.snapshot().calibrate_all.endings;

        adapter.start_calibrate_all();
        let state = adapter.snapshot().calibrate_all;
        assert_eq!(state.endings, endings + 1, "it tried again");
        assert_eq!(
            state.zone.expect("still the zone's run").name,
            "Downstairs",
            "never a whole run"
        );

        adapter.delete_zone("zone:1");
        assert!(
            adapter.snapshot().calibrate_all.zone.is_none(),
            "the card's button reads Calibrate All"
        );
        adapter.start_calibrate_all();
        assert!(
            adapter.snapshot().calibrate_all.zone.is_none(),
            "with the zone gone, a whole run"
        );
    }

    // covers: S235, S255
    #[test]
    fn a_zone_with_a_member_that_sits_out_opens_its_sheet_before_any_sweep() {
        let headphones = || crate::audio::outputs::DeviceTraits {
            form_factor: Some(3),
            enumerator: Some("BTHENUM".to_owned()),
            ..Default::default()
        };
        let mut adapter = zone_adapter(&["bluetooth", "tv"]);
        adapter.audio.set_output_traits("bluetooth", headphones());
        for id in ["builtin", "bluetooth", "tv"] {
            turn_on(&mut adapter, id);
        }
        let endings = adapter.snapshot().calibrate_all.endings;
        adapter.start_calibrate_zone("zone:1");
        let state = adapter.snapshot().calibrate_all;
        assert_eq!(state.phase, AllPhase::Idle, "nothing was tried yet");
        assert_eq!(state.endings, endings);
        assert!(state.shown);
        assert_eq!(state.zone.expect("the zone's sheet").name, "Downstairs");

        adapter.start_calibrate_all();
        let state = adapter.snapshot().calibrate_all;
        assert_eq!(state.endings, endings + 1, "the sheet's button runs it");
        assert_eq!(state.zone.expect("still the zone's").name, "Downstairs");

        // Sitting out in another zone, it is no reason to wait.
        let mut adapter = zone_adapter(&["tv"]);
        adapter.audio.set_output_traits("bluetooth", headphones());
        for id in ["builtin", "bluetooth", "tv"] {
            turn_on(&mut adapter, id);
        }
        let endings = adapter.snapshot().calibrate_all.endings;
        adapter.start_calibrate_zone("zone:1");
        assert_eq!(adapter.snapshot().calibrate_all.endings, endings + 1);
    }

    // covers: S255
    #[test]
    fn a_zone_renamed_while_its_results_show_takes_its_new_name_on_the_card() {
        let mut adapter = zone_adapter(&["bluetooth", "tv"]);
        turn_on(&mut adapter, "builtin");
        turn_on(&mut adapter, "bluetooth");
        adapter.start_calibrate_zone("zone:1");
        adapter.rename_zone("zone:1", "Upstairs");
        let state = adapter.snapshot().calibrate_all;
        assert_eq!(state.zone.expect("the zone's sheet").name, "Upstairs");
    }

    // covers: S240, S255
    #[test]
    fn a_deleted_measured_zone_leaves_the_card_even_when_its_id_comes_back() {
        let mut adapter = zone_adapter(&["bluetooth", "tv"]);
        turn_on(&mut adapter, "builtin");
        turn_on(&mut adapter, "bluetooth");
        adapter.start_calibrate_zone("zone:1");
        adapter.delete_zone("zone:1");
        // A settings file read late still holds the zone under its old ID.
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![key("bluetooth"), key("tv")])],
            ..Settings::default()
        });
        assert!(
            adapter.snapshot().calibrate_all.zone.is_none(),
            "the card's button reads Calibrate All for good"
        );

        let mut adapter = zone_adapter(&["bluetooth", "tv"]);
        zone_running(&mut adapter);
        adapter.delete_zone("zone:1");
        ended_as_a_change(&mut adapter);
    }

    /// A Calibrate Zone run over zone:1 that has just started.
    fn zone_running(adapter: &mut AudioAdapter<MockBackend>) {
        adapter.calibrate_all.run = Some(crate::audio::calibrate_all::tests::zone_run());
        adapter.calibrate_all.zone = Some(MeasuredZone {
            id: "zone:1".to_owned(),
            members: vec![key("bluetooth"), key("tv")],
        });
        adapter.stop_calibrate_all_for_zones(false);
        assert!(
            adapter.calibrate_all.run.as_ref().unwrap().is_running(),
            "the zone as it was keeps the run going"
        );
    }

    fn ended_as_a_change(adapter: &mut AudioAdapter<MockBackend>) {
        let _ = adapter.tick_calibrate_all();
        let all = &adapter.calibrate_all;
        assert!(all.run.is_none(), "the outputs are given back");
        assert!(all.sheet.is_none(), "nothing measured, nothing to apply");
        assert_eq!(all.phase, AllPhase::Ended(EndReason::SpeakersChanged));
    }

    // covers: S240, S255
    #[test]
    fn a_zone_click_ends_the_run_and_applies_nothing() {
        let mut adapter = zone_adapter(&["bluetooth", "tv"]);
        zone_running(&mut adapter);
        adapter.toggle_zone("zone:1");
        ended_as_a_change(&mut adapter);
    }

    // covers: S240, S255
    #[test]
    fn deleting_the_measured_zone_ends_the_run() {
        let mut adapter = zone_adapter(&["bluetooth", "tv"]);
        zone_running(&mut adapter);
        assert!(adapter.zones.delete("zone:1"));
        ended_as_a_change(&mut adapter);

        let mut adapter = zone_adapter(&["bluetooth", "tv"]);
        zone_running(&mut adapter);
        assert!(adapter.zones.remove_speaker(&key("tv")));
        ended_as_a_change(&mut adapter);
    }

    // covers: S240
    #[test]
    fn a_whole_run_cancelled_before_any_row_drops_the_table_and_says_why() {
        let mut adapter = zone_adapter(&["bluetooth", "tv"]);
        adapter.calibrate_all.run = Some(crate::audio::calibrate_all::tests::whole_run());
        adapter.cancel_calibrate_all();
        let all = &adapter.calibrate_all;
        assert!(all.run.is_none(), "the outputs are given back");
        assert!(all.sheet.is_none(), "no empty table");
        assert_ne!(all.phase, AllPhase::Idle, "the card says why it stopped");
    }

    // covers: S71, S249
    #[test]
    fn a_zone_volume_change_reaches_the_playing_members_as_a_master_change_does() {
        let (mut adapter, fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![key(SPEAKERS), cc(CAST_KITCHEN)])],
            ..Settings::default()
        });
        adapter.poll();
        adapter.set_speaker_enabled(&key(SPEAKERS), true);
        adapter.set_speaker_enabled(&key(HEADPHONES), true);
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        fake.report(HostEvent::Session {
            attempt: AttemptId(1),
            device: cast_device(CAST_KITCHEN),
            event: SessionEvent::Playing,
        });
        adapter.poll();
        adapter.set_speaker_volume(&key(SPEAKERS), 30.0);
        adapter.set_speaker_volume(&cc(CAST_KITCHEN), 50.0);
        adapter.set_master_volume(50.0);
        let gain = |adapter: &AudioAdapter<MockBackend>, id| {
            adapter.audio.playing_params(id).expect("playing").gain
        };
        assert_eq!(
            gain(&adapter, SPEAKERS),
            zoned_output_gain(30.0, 80.0, 50.0) as f32
        );
        assert_eq!(
            gain(&adapter, HEADPHONES),
            output_gain(DEFAULT_LOCAL_POSITION, 50.0) as f32,
            "in no zone: the gain of before"
        );
        // The row at 50 in the zone at 80; the master sends nothing (S415).
        assert_eq!(fake.state().volumes, [0.5]);

        adapter.set_zone_volume("zone:1", 25.0);
        assert_eq!(
            gain(&adapter, SPEAKERS),
            zoned_output_gain(30.0, 25.0, 50.0) as f32
        );
        let volumes = fake.state().volumes.clone();
        assert_eq!(volumes.len(), 2);
        assert!((volumes[1] - 0.25 * 0.625).abs() < 1e-9, "{volumes:?}");
        assert_eq!(adapter.snapshot().zones[0].volume, 25.0);
        let state = adapter.snapshot();
        assert_eq!(
            state.speaker(&key(SPEAKERS)).unwrap().volume,
            30.0,
            "own stays"
        );
        assert_eq!(state.master_volume, 50.0, "the master stays");

        adapter.set_zone_volume("zone:9", 10.0);
        assert_eq!(fake.state().volumes.len(), 2, "no such zone: nothing");
    }

    /// [`airplay_adapter`] with Kitchen playing on row 50 in zone:1 at 10, so
    /// its own volume is 500 (S290).
    fn airplay_in_a_low_zone() -> (AudioAdapter<MockBackend>, FakeAirPlay, Device) {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        let id = ap(&kitchen);
        adapter.restore(Settings {
            speaker_zones: vec![SavedZone {
                volume: 10.0,
                ..zone(vec![id.clone()])
            }],
            ..Settings::default()
        });
        adapter.poll();
        adapter.set_speaker_enabled(&id, true);
        fake.state(&kitchen, AirPlayState::Playing);
        adapter.poll();
        adapter.set_speaker_volume(&id, 50.0);
        fake.take_calls();
        (adapter, fake, kitchen)
    }

    /// The levels, 0 to 100, `device` was sent since the last look.
    fn levels_sent(fake: &FakeAirPlay, device: &Device) -> Vec<f64> {
        use audiosync_airplay::volume::Volume;
        fake.take_calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Add { id, volume, .. } | Call::Volume(id, volume) if id == id_of(device) => {
                    Some(match volume {
                        Volume::Db(db) => ((db + 30.0) / 0.3 * 1e6).round() / 1e6,
                        Volume::Muted => 0.0,
                    })
                }
                _ => None,
            })
            .collect()
    }

    // covers: S518
    #[test]
    fn an_airplay_speaker_that_leaves_its_zone_plays_on_as_it_was() {
        type Edit = fn(&mut AudioAdapter<MockBackend>, &str);
        let edits: [(&str, Edit); 3] = [
            ("taken out", |adapter, id| adapter.remove_from_zone(id)),
            ("its zone deleted", |adapter, _| {
                adapter.delete_zone("zone:1");
            }),
            ("into a new zone", |adapter, id| {
                adapter.new_zone_with(id, "Upstairs");
            }),
        ];
        for (how, edit) in edits {
            let (mut adapter, fake, kitchen) = airplay_in_a_low_zone();
            edit(&mut adapter, &ap(&kitchen));
            let sent = levels_sent(&fake, &kitchen);
            assert!(sent.is_empty(), "{how}: {sent:?}");
            let row = speaker_of(&adapter, &ap(&kitchen));
            assert_eq!((row.volume, row.own_volume), (50.0, Some(50.0)), "{how}");
        }
    }

    // covers: S518
    #[test]
    fn a_speaker_moved_to_another_zone_is_never_louder_and_gets_one_level() {
        let cases: [(f64, &[f64], f64); 3] =
            [(80.0, &[], 50.0), (50.0, &[], 50.0), (30.0, &[30.0], 30.0)];
        for (volume, sent, row) in cases {
            let (mut adapter, fake, kitchen) = airplay_in_a_low_zone();
            adapter.new_zone_with(&key(HEADPHONES), "Upstairs");
            adapter.set_zone_volume("zone:2", volume);
            adapter.move_to_zone(&ap(&kitchen), "zone:2");
            assert_eq!(levels_sent(&fake, &kitchen), sent, "into {volume}");
            let shown = speaker_of(&adapter, &ap(&kitchen)).volume;
            assert_eq!(shown, row, "50 as heard, into a zone at {volume}");
        }
    }

    // covers: S518, S253
    #[test]
    fn a_speaker_taken_out_of_its_zone_and_put_back_has_its_row_back() {
        let (mut adapter, fake, kitchen) = airplay_in_a_low_zone();
        let desk = key(HEADPHONES);
        turn_on(&mut adapter, HEADPHONES);
        adapter.move_to_zone(&desk, "zone:1");
        adapter.set_speaker_volume(&desk, 50.0);
        adapter.set_speaker_volume(&ap(&kitchen), 5.0);
        adapter.save_preset("Evening").expect("both are on");
        let preset = adapter.presets[0].id.clone();
        fake.take_calls();
        for id in [ap(&kitchen), desk.clone()] {
            for _ in 0..3 {
                adapter.remove_from_zone(&id);
                adapter.move_to_zone(&id, "zone:1");
            }
        }
        let sent = levels_sent(&fake, &kitchen);
        assert!(sent.is_empty(), "{sent:?}");
        assert_eq!(speaker_of(&adapter, &ap(&kitchen)).volume, 5.0);
        let own = speaker_of(&adapter, &desk).volume;
        assert!((own - 50.0).abs() < 1e-6, "{own}, not a tenth each time");
        assert_eq!(adapter.current_preset(), Some(preset));
    }

    // covers: S518
    #[test]
    fn a_speaker_louder_than_a_zone_joins_it_at_100_and_plays_quieter() {
        let (mut adapter, fake, kitchen) = airplay_in_a_low_zone();
        adapter.remove_from_zone(&ap(&kitchen));
        adapter.move_to_zone(&ap(&kitchen), "zone:1");
        assert_eq!(levels_sent(&fake, &kitchen), [10.0], "50 before");
        let row = speaker_of(&adapter, &ap(&kitchen));
        assert_eq!((row.volume, row.own_volume), (10.0, Some(100.0)));
    }

    // covers: S518
    #[test]
    fn a_cast_speaker_and_an_output_that_join_a_zone_play_on_as_they_were() {
        let (mut adapter, fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_zones: vec![SavedZone {
                volume: 50.0,
                ..zone(Vec::new())
            }],
            ..Settings::default()
        });
        adapter.poll();
        for id in [key(SPEAKERS), cc(CAST_KITCHEN)] {
            adapter.set_speaker_enabled(&id, true);
        }
        cast_first_status(&mut adapter, &fake, 0.2);
        adapter.set_speaker_volume(&key(SPEAKERS), 20.0);
        let gain = |adapter: &AudioAdapter<MockBackend>| {
            let playing = adapter.audio.playing_params(SPEAKERS);
            playing.expect("playing").gain
        };
        let (sent, before) = (fake.state().volumes.len(), gain(&adapter));

        for id in [key(SPEAKERS), cc(CAST_KITCHEN)] {
            adapter.move_to_zone(&id, "zone:1");
        }
        assert_eq!(fake.state().volumes.len(), sent, "the device is sent none");
        let now = gain(&adapter);
        assert!((now / before - 1.0).abs() < 1e-3, "{before} became {now}");
        assert_eq!(speaker_of(&adapter, &key(SPEAKERS)).volume, 40.0);
        assert_eq!(speaker_of(&adapter, &cc(CAST_KITCHEN)).volume, 20.0);
    }

    // covers: S518, S247
    #[test]
    fn a_pair_that_takes_its_members_place_in_a_zone_keeps_its_level() {
        use crate::audio::airplay::tests::stereo_pair;

        const PAIR: &str = "ap:pair:5f0c";
        let (mut adapter, fake, _) = airplay2_adapter(true);
        let (pair, left, right) = stereo_pair();
        fake.appear_in(&left, &pair);
        fake.appear_in(&right, &pair);
        fake.target(&pair);
        adapter.poll();
        adapter.set_speaker_volume(PAIR, 20.0);
        adapter.add_zone("Lounge", &[ap(&left)]);
        adapter.set_zone_volume("zone:1", 50.0);
        adapter.use_target_instead(&ap(&left));
        assert_eq!(adapter.snapshot().zones[0].members, [PAIR.to_owned()]);
        let row = speaker_of(&adapter, PAIR);
        assert_eq!((row.volume, row.own_volume), (20.0, Some(40.0)));
    }

    // covers: S518
    #[test]
    fn a_cast_speaker_and_an_output_that_leave_their_zone_play_on_as_they_were() {
        let (mut adapter, fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_zones: vec![SavedZone {
                volume: 10.0,
                ..zone(vec![key(SPEAKERS), cc(CAST_KITCHEN)])
            }],
            ..Settings::default()
        });
        adapter.poll();
        for id in [key(SPEAKERS), cc(CAST_KITCHEN)] {
            adapter.set_speaker_enabled(&id, true);
        }
        fake.report(HostEvent::Session {
            attempt: AttemptId(1),
            device: cast_device(CAST_KITCHEN),
            event: SessionEvent::Playing,
        });
        adapter.poll();
        for id in [key(SPEAKERS), cc(CAST_KITCHEN)] {
            adapter.set_speaker_volume(&id, 50.0);
        }
        let gain = |adapter: &AudioAdapter<MockBackend>| {
            adapter
                .audio
                .playing_params(SPEAKERS)
                .expect("playing")
                .gain
        };
        let (sent, before) = (fake.state().volumes.len(), gain(&adapter));

        adapter.delete_zone("zone:1");
        assert_eq!(fake.state().volumes.len(), sent, "the device is sent none");
        assert!(
            (gain(&adapter) / before - 1.0).abs() < 1e-3,
            "{before} became {}",
            gain(&adapter)
        );
        assert_eq!(speaker_of(&adapter, &key(SPEAKERS)).volume.round(), 5.0);
        // The answer to the row move of before comes only now.
        cast_first_status(&mut adapter, &fake, 0.5);
        assert_eq!(speaker_of(&adapter, &cc(CAST_KITCHEN)).volume, 50.0);
        assert_eq!(fake.state().volumes.len(), sent);
    }

    // covers: S518, S415
    #[test]
    fn a_level_set_on_a_speaker_in_a_zone_at_0_stays_when_it_leaves_the_zone() {
        let (mut adapter, fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![cc(CAST_KITCHEN)])],
            ..Settings::default()
        });
        adapter.poll();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        cast_first_status(&mut adapter, &fake, 0.4);
        adapter.set_zone_volume("zone:1", 0.0);
        cast_first_status(&mut adapter, &fake, 0.0);
        cast_first_status(&mut adapter, &fake, 0.3);
        assert_eq!(speaker_of(&adapter, &cc(CAST_KITCHEN)).volume, 30.0);
        let sent = fake.state().volumes.len();

        adapter.remove_from_zone(&cc(CAST_KITCHEN));
        assert_eq!(fake.state().volumes.len(), sent, "the device is sent none");
        assert_eq!(speaker_of(&adapter, &cc(CAST_KITCHEN)).volume, 30.0);
    }

    // covers: S518
    #[test]
    fn a_zone_deleted_while_its_speakers_are_off_leaves_each_at_the_level_heard() {
        let (mut adapter, fake, kitchen) = airplay_in_a_low_zone();
        adapter.move_to_zone(&key(HEADPHONES), "zone:1");
        adapter.set_speaker_volume(&key(HEADPHONES), 50.0);
        adapter.set_speaker_enabled(&ap(&kitchen), false);
        adapter.poll();

        adapter.delete_zone("zone:1");
        assert_eq!(speaker_of(&adapter, &ap(&kitchen)).volume, 50.0);
        assert_eq!(speaker_of(&adapter, &key(HEADPHONES)).volume.round(), 5.0);
        fake.take_calls();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        assert_eq!(levels_sent(&fake, &kitchen).last(), Some(&50.0));
    }

    // covers: S518, S212
    #[test]
    fn a_speaker_not_on_the_network_is_saved_at_the_level_heard_when_its_zone_is_deleted() {
        let attic = device(3, "Attic", OPEN_TXT);
        for (mut adapter, sender) in [(airplay_adapter().0, true), (adapter(), false)] {
            adapter.restore(Settings {
                airplay: BTreeMap::from([(
                    id_of(&attic),
                    SavedSpeaker {
                        volume: 500.0,
                        ..SavedSpeaker::default()
                    },
                )]),
                speaker_zones: vec![SavedZone {
                    volume: 10.0,
                    ..zone(vec![ap(&attic)])
                }],
                ..Settings::default()
            });
            adapter.poll();
            adapter.delete_zone("zone:1");
            let saved = adapter.current_settings();
            assert_eq!(
                saved.airplay[&id_of(&attic)].volume,
                50.0,
                "with a sender: {sender}"
            );
        }
    }

    // covers: S246
    #[test]
    fn a_zone_members_own_row_keeps_one_cast_speaker_at_a_time() {
        let (mut adapter, _fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![cc(CAST_KITCHEN), cc(CAST_LIVING), key(SPEAKERS)])],
            ..Settings::default()
        });
        adapter.poll();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        adapter.set_speaker_enabled(&cc(CAST_LIVING), true);
        assert!(messages(&adapter).contains(&cast_cant_play("Living Room", UiCastProblem::Busy)));
        let state = adapter.snapshot();
        assert!(!state.speaker(&cc(CAST_LIVING)).unwrap().enabled);

        adapter.set_speaker_enabled(&key(SPEAKERS), true);
        adapter.only_this_speaker(&cc(CAST_LIVING));
        let state = adapter.snapshot();
        assert!(state.running, "streaming goes on");
        assert!(state.speaker(&cc(CAST_LIVING)).unwrap().enabled);
        assert!(!state.speaker(&cc(CAST_KITCHEN)).unwrap().enabled);
        assert!(!enabled(&adapter, SPEAKERS));
        assert_eq!(state.zones[0].members.len(), 3, "nobody leaves the zone");
    }

    // covers: S162, S246
    #[test]
    fn only_this_speaker_between_cast_members_never_stops_streaming() {
        let (mut adapter, _fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![cc(CAST_KITCHEN), cc(CAST_LIVING)])],
            ..Settings::default()
        });
        adapter.poll();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        assert!(adapter.snapshot().running);
        let captures = adapter.audio.driver().captures_started().len();

        adapter.only_this_speaker(&cc(CAST_LIVING));
        let state = adapter.snapshot();
        assert!(state.running);
        assert!(state.speaker(&cc(CAST_LIVING)).unwrap().enabled);
        assert!(!state.speaker(&cc(CAST_KITCHEN)).unwrap().enabled);
        assert_eq!(
            adapter.audio.driver().captures_started().len(),
            captures,
            "streaming never stopped in between"
        );
    }

    // covers: S246
    #[test]
    fn a_zone_click_turns_on_its_present_members_and_one_cast_speaker() {
        let (mut adapter, _fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![
                key(SPEAKERS),
                cc(CAST_KITCHEN),
                cc(CAST_LIVING),
                key("gone"),
            ])],
            ..Settings::default()
        });
        adapter.poll();
        adapter.toggle_zone("zone:1");
        let state = adapter.snapshot();
        assert!(state.running);
        assert!(enabled(&adapter, SPEAKERS) && !enabled(&adapter, HEADPHONES));
        assert!(state.speaker(&cc(CAST_KITCHEN)).unwrap().enabled);
        assert!(
            !state.speaker(&cc(CAST_LIVING)).unwrap().enabled,
            "one Cast speaker at a time"
        );
        assert!(
            !messages(&adapter).contains(&cast_cant_play("Living Room", UiCastProblem::Busy)),
            "the click never tries the second one"
        );

        adapter.toggle_zone("zone:1");
        let state = adapter.snapshot();
        assert!(!state.running, "its speakers were the last ones on");
        assert!(!enabled(&adapter, SPEAKERS));
        assert!(!state.speaker(&cc(CAST_KITCHEN)).unwrap().enabled);
        adapter.toggle_zone("zone:9");
        assert!(!adapter.snapshot().running, "no such zone: nothing");
    }

    // covers: S257
    #[test]
    fn a_phone_zone_click_or_recall_leaves_a_code_asking_member_off_with_a_notice() {
        let (mut adapter, fake, tv) = apple_tv_adapter();
        let tv_id = ap(&tv);
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![key(SPEAKERS), tv_id.clone()])],
            speaker_presets: vec![saved_preset(&[
                (key(HEADPHONES), Some(40.0)),
                (tv_id.clone(), Some(20.0)),
            ])],
            ..Settings::default()
        });
        adapter.poll();
        fake.take_calls();
        let pair_first = NoticeMessage::PairFirst {
            speaker: "Den TV".to_owned(),
        };
        let keep_off = [tv_id.clone()];

        adapter.toggle_zone_from_phone("zone:1", &keep_off);
        assert!(enabled(&adapter, SPEAKERS));
        assert!(!speaker_of(&adapter, &tv_id).enabled);
        assert!(!fake.take_calls().contains(&Call::StartPairing(id_of(&tv))));
        assert_eq!(adapter.snapshot().pin_prompt, None);
        assert!(messages(&adapter).contains(&pair_first));

        adapter.dismiss_all_notices();
        adapter.recall_preset_from_phone("preset:1", &keep_off);
        assert!(enabled(&adapter, HEADPHONES) && !enabled(&adapter, SPEAKERS));
        assert!(!speaker_of(&adapter, &tv_id).enabled);
        assert!(!fake.take_calls().contains(&Call::StartPairing(id_of(&tv))));
        assert!(messages(&adapter).contains(&pair_first));

        adapter.recall_preset("preset:1");
        assert!(
            fake.take_calls().contains(&Call::StartPairing(id_of(&tv))),
            "a recall at the PC still pairs it"
        );
    }

    // covers: S257, S265
    #[test]
    fn a_phone_recall_whose_every_member_asks_for_a_code_posts_no_preset_notice() {
        let (mut adapter, _fake, tv) = apple_tv_adapter();
        let tv_id = ap(&tv);
        adapter.restore(Settings {
            speaker_presets: vec![saved_preset(&[(tv_id.clone(), Some(20.0))])],
            ..Settings::default()
        });
        adapter.poll();

        adapter.recall_preset_from_phone("preset:1", std::slice::from_ref(&tv_id));
        assert_eq!(preset_notices(&adapter), Vec::new());
        assert!(messages(&adapter).contains(&NoticeMessage::PairFirst {
            speaker: "Den TV".to_owned(),
        }));
    }

    // covers: S257
    #[test]
    fn a_phone_command_that_panics_midway_still_ends_the_phone_mark() {
        let _serial = crate::debug_log::PANIC_SERIAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mut adapter, _fake, tv) = apple_tv_adapter();
        let tv_id = ap(&tv);
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![key(SPEAKERS), tv_id.clone()])],
            ..Settings::default()
        });
        adapter.poll();
        adapter.clock = || panic!("the notice's clock fails");

        let phone = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            adapter.toggle_zone_from_phone("zone:1", std::slice::from_ref(&tv_id));
        }));
        assert!(phone.is_err(), "the phone's notice panics");

        assert!(
            !adapter.from_phone,
            "a later switch at the PC starts an attempt"
        );
    }

    // covers: S246
    #[test]
    fn a_zone_click_leaves_a_cast_speaker_outside_the_zone_on() {
        let (mut adapter, _fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![key(SPEAKERS), cc(CAST_KITCHEN)])],
            ..Settings::default()
        });
        adapter.poll();
        adapter.set_speaker_enabled(&cc(CAST_LIVING), true);
        adapter.toggle_zone("zone:1");
        let living =
            |adapter: &AudioAdapter<MockBackend>| speaker_of(adapter, &cc(CAST_LIVING)).enabled;
        assert!(enabled(&adapter, SPEAKERS) && living(&adapter));
        assert!(!speaker_of(&adapter, &cc(CAST_KITCHEN)).enabled);
        // The Cast member left off counts neither way: the next click is off.
        adapter.toggle_zone("zone:1");
        assert!(!enabled(&adapter, SPEAKERS) && living(&adapter));
        assert!(adapter.snapshot().running);
    }

    // covers: S248
    #[test]
    fn the_groups_become_zones_once_and_are_saved_with_the_mark() {
        let mut adapter = adapter();
        adapter.restore(Settings {
            groups: vec![
                SavedGroup {
                    id: "group:1".to_owned(),
                    name: "Desk".to_owned(),
                    members: vec![key(SPEAKERS), key(HEADPHONES)],
                },
                SavedGroup {
                    id: "group:2".to_owned(),
                    name: "Group 2".to_owned(),
                    members: vec![key(HEADPHONES)],
                },
            ],
            speaker_zones_migrated: false,
            ..Settings::default()
        });
        let members: Vec<(String, Vec<String>)> = adapter
            .snapshot()
            .zones
            .into_iter()
            .map(|zone| (zone.id, zone.members))
            .collect();
        assert_eq!(
            members,
            [
                ("group:1".to_owned(), vec![key(SPEAKERS), key(HEADPHONES)]),
                ("group:2".to_owned(), Vec::new()),
            ]
        );
        let saved = adapter.current_settings();
        assert!(saved.speaker_zones_migrated);
        assert_eq!(saved.groups.len(), 2, "the groups stay");
        assert_eq!(
            saved.speaker_zones[1],
            SavedZone {
                id: "group:2".to_owned(),
                name: "Group 2".to_owned(),
                members: Vec::new(),
                volume: 100.0,
                member_names: BTreeMap::new(),
            }
        );
        // A later launch keeps the zones as saved, whatever the groups are.
        let mut later = adapter.current_settings();
        later.groups.clear();
        adapter.restore(later);
        assert_eq!(adapter.snapshot().zones.len(), 2);
    }

    fn saved_preset(members: &[(String, Option<f64>)]) -> SavedPreset {
        SavedPreset {
            id: "preset:1".to_owned(),
            name: "Evening".to_owned(),
            members: members
                .iter()
                .map(|(key, volume)| settings::SavedPresetMember {
                    key: key.clone(),
                    volume: *volume,
                })
                .collect(),
            zones: vec![
                settings::SavedPresetZone {
                    id: "zone:1".to_owned(),
                    volume: 45.0,
                },
                settings::SavedPresetZone {
                    id: presets::FOLDED_ZONE.to_owned(),
                    volume: 70.0,
                },
            ],
            master_volume: Some(70.0),
            gains_db: [2.0; audiosync_core::eq::BAND_COUNT],
            reference_member: true,
        }
    }

    // covers: S252
    #[test]
    fn recall_leaves_delays_offsets_and_zone_members_untouched() {
        let mut audio = MockBackend::empty();
        audio.connect_output_as("builtin", "Built-in", OutputKind::BuiltIn);
        audio.connect_output(SPEAKERS, "Speakers");
        audio.connect_output(HEADPHONES, "Headphones");
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![key(SPEAKERS)])],
            speaker_presets: vec![saved_preset(&[
                (key(HEADPHONES), Some(40.0)),
                (key("gone"), Some(10.0)),
            ])],
            auto_connect: BTreeSet::from([key(SPEAKERS)]),
            ..Settings::default()
        });
        adapter.poll();
        turn_on(&mut adapter, "builtin");
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_delay(&key(SPEAKERS), 120.0);
        adapter.set_speaker_delay(&key(HEADPHONES), -40.0);
        let delays = |adapter: &AudioAdapter<MockBackend>| -> Vec<(String, Option<f64>, bool)> {
            adapter
                .snapshot()
                .speakers
                .into_iter()
                .map(|speaker| (speaker.id, speaker.delay_ms, speaker.auto_connect))
                .collect()
        };
        let before = delays(&adapter);
        let zones_before = adapter.snapshot().zones;

        let left = adapter
            .recall_preset("preset:1")
            .expect("the preset exists");
        assert_eq!(left, [(String::new(), LeftOff::NotFound)]);
        assert!(enabled(&adapter, HEADPHONES) && !enabled(&adapter, SPEAKERS));
        assert!(
            !enabled(&adapter, "builtin"),
            "the reference output goes off like any other"
        );
        assert!(adapter.snapshot().running);
        assert_eq!(delays(&adapter), before);
        let zones_after = adapter.snapshot().zones;
        assert_eq!(zones_after[0].members, zones_before[0].members);
        assert_eq!(zones_after[0].volume, 45.0);
        assert_eq!(speaker_of(&adapter, &key(HEADPHONES)).volume, 40.0);
        assert_eq!(adapter.snapshot().master_volume, 70.0);
        assert_eq!(adapter.recall_preset("preset:9"), None);
    }

    // covers: S252, S286
    #[test]
    fn a_recall_after_a_relaunch_names_a_missing_member_by_its_zone_name() {
        const DAC: &str = "{0.0.0.00000000}.{kitchen-dac}";
        let mut adapter = AudioAdapter::new(
            MockBackend::empty(),
            || "09.41".to_owned(),
            DebugLog::default(),
        );
        let mut kitchen = zone(vec![key(DAC)]);
        kitchen
            .member_names
            .insert(key(DAC), "Kitchen DAC".to_owned());
        adapter.restore(Settings {
            speaker_zones: vec![kitchen],
            speaker_presets: vec![saved_preset(&[(key(DAC), Some(40.0))])],
            ..Settings::default()
        });
        adapter.poll();

        let left = adapter
            .recall_preset("preset:1")
            .expect("the preset exists");
        assert_eq!(left, [("Kitchen DAC".to_owned(), LeftOff::NotFound)]);
    }

    // covers: S252
    #[test]
    fn a_recalled_zone_volume_reaches_the_playing_members() {
        let (mut adapter, fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![key(SPEAKERS), cc(CAST_KITCHEN)])],
            speaker_presets: vec![saved_preset(&[
                (key(SPEAKERS), Some(30.0)),
                (cc(CAST_KITCHEN), Some(50.0)),
            ])],
            ..Settings::default()
        });
        adapter.poll();
        adapter.set_speaker_enabled(&key(SPEAKERS), true);
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        fake.report(HostEvent::Session {
            attempt: AttemptId(1),
            device: cast_device(CAST_KITCHEN),
            event: SessionEvent::Playing,
        });
        adapter.poll();
        adapter.set_speaker_volume(&key(SPEAKERS), 30.0);
        adapter.set_speaker_volume(&cc(CAST_KITCHEN), 50.0);

        let left = adapter
            .recall_preset("preset:1")
            .expect("the preset exists");
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(
            adapter
                .audio
                .playing_params(SPEAKERS)
                .expect("playing")
                .gain,
            zoned_output_gain(30.0, 45.0, 70.0) as f32
        );
        // Zone × own: 0.45 × 0.5.
        let cast = *fake.state().volumes.last().expect("a Cast volume");
        assert!((cast - 0.225).abs() < 1e-9, "{cast}");
        assert_eq!(adapter.current_preset().as_deref(), Some("preset:1"));
    }

    // covers: S252, S253, S518
    #[test]
    fn a_recall_plays_a_speaker_whose_zone_is_gone_as_loud_as_when_it_was_saved() {
        for phone in [false, true] {
            let (mut adapter, fake, kitchen) = airplay_in_a_low_zone();
            adapter.save_preset("Evening").expect("a speaker is on");
            let preset = adapter.presets[0].id.clone();
            adapter.delete_zone("zone:1");
            assert_eq!(adapter.current_preset(), Some(preset.clone()));

            adapter.set_speaker_volume(&ap(&kitchen), 20.0);
            fake.take_calls();
            if phone {
                adapter.recall_preset_from_phone(&preset, &[]);
            } else {
                adapter.recall_preset(&preset);
            }
            assert_eq!(levels_sent(&fake, &kitchen), [50.0], "phone: {phone}");
            assert_eq!(adapter.current_preset(), Some(preset));
        }
    }

    // covers: S245, S252, S518
    #[test]
    fn a_speaker_taken_out_before_its_zone_is_deleted_recalls_as_loud_as_it_was() {
        let (mut adapter, fake, kitchen) = airplay_in_a_low_zone();
        adapter.save_preset("Evening").expect("a speaker is on");
        let preset = adapter.presets[0].id.clone();
        adapter.remove_from_zone(&ap(&kitchen));
        adapter.delete_zone("zone:1");
        adapter.set_speaker_volume(&ap(&kitchen), 20.0);
        fake.take_calls();
        adapter.recall_preset(&preset);
        assert_eq!(levels_sent(&fake, &kitchen), [50.0], "not a tenth of it");
        let mut zones = adapter.presets[0].zones.iter();
        assert!(zones.all(|zone| zone.id != "zone:1"));
    }

    // covers: S245, S252, S518
    #[test]
    fn deleting_a_zone_leaves_the_presets_other_speakers_as_loud_as_they_were() {
        for volume in [10.0, 0.0] {
            let mut adapter = preset_adapter(Vec::new());
            for (id, own) in [(SPEAKERS, 50.0), (HEADPHONES, 60.0)] {
                turn_on(&mut adapter, id);
                adapter.set_speaker_volume(&key(id), own);
            }
            adapter.set_zone_volume("zone:1", volume);
            Backend::save_preset(&mut adapter, "Evening").expect("saved");
            adapter.delete_zone("zone:1");
            for id in [SPEAKERS, HEADPHONES] {
                adapter.set_speaker_volume(&key(id), 20.0);
            }
            adapter.recall_preset("preset:1");
            let own = [SPEAKERS, HEADPHONES].map(|id| speaker_of(&adapter, &key(id)).volume);
            let heard = [50.0 * volume / 100.0, 60.0];
            assert_eq!(own, heard, "the zone at {volume}");
        }
    }

    // covers: S251, S252, S518
    #[test]
    fn an_older_files_preset_plays_no_speaker_louder_once_its_zone_is_gone() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        let stored = |id: &str, volume| settings::SavedPresetZone {
            id: id.to_owned(),
            volume,
        };
        adapter.restore(Settings {
            speaker_presets: vec![SavedPreset {
                zones: vec![
                    stored("zone:1", 45.0),
                    stored("zone:2", 10.0),
                    stored(presets::FOLDED_ZONE, 70.0),
                ],
                ..saved_preset(&[(ap(&kitchen), Some(500.0))])
            }],
            ..Settings::default()
        });
        adapter.poll();
        adapter.recall_preset("preset:1");
        assert_eq!(levels_sent(&fake, &kitchen), [50.0]);
    }

    // covers: S251, S252, S518
    #[test]
    fn an_older_files_preset_plays_a_speaker_at_the_zone_it_left_when_another_is_gone() {
        let (mut adapter, fake, kitchen, _) = airplay_adapter();
        let stored = |id: &str, volume| settings::SavedPresetZone {
            id: id.to_owned(),
            volume,
        };
        adapter.restore(Settings {
            speaker_zones: vec![SavedZone {
                volume: 10.0,
                ..zone(Vec::new())
            }],
            speaker_presets: vec![SavedPreset {
                zones: vec![
                    stored("zone:1", 10.0),
                    stored("zone:2", 50.0),
                    stored(presets::FOLDED_ZONE, 70.0),
                ],
                ..saved_preset(&[(ap(&kitchen), Some(500.0))])
            }],
            ..Settings::default()
        });
        adapter.poll();
        adapter.recall_preset("preset:1");
        assert_eq!(levels_sent(&fake, &kitchen), [50.0], "as it was heard");
    }

    // covers: S251, S252, S518
    #[test]
    fn a_zone_deleted_in_an_older_version_goes_into_its_presets_own_volumes_once() {
        let stored = |id: &str, volume| settings::SavedPresetZone {
            id: id.to_owned(),
            volume,
        };
        let mut saved = Settings {
            speaker_presets: vec![SavedPreset {
                zones: vec![stored("zone:1", 10.0), stored(presets::FOLDED_ZONE, 70.0)],
                ..saved_preset(&[(key(SPEAKERS), Some(50.0))])
            }],
            ..Settings::default()
        };
        for launch in ["the first", "the next"] {
            let mut adapter = adapter();
            adapter.restore(saved);
            adapter.poll();
            adapter.recall_preset("preset:1");
            let own = speaker_of(&adapter, &key(SPEAKERS)).volume;
            assert_eq!(own, 5.0, "as it was heard, at {launch} launch");
            saved = adapter.current_settings();
            let mut zones = saved.speaker_presets[0].zones.iter();
            assert!(zones.all(|zone| zone.id != "zone:1"), "{launch} launch");
        }
    }

    // covers: S252, S518
    #[test]
    fn a_recall_sends_a_playing_cast_speaker_one_level() {
        let (mut adapter, fake) = cast_adapter();
        let stored = |id: &str, volume| settings::SavedPresetZone {
            id: id.to_owned(),
            volume,
        };
        adapter.restore(Settings {
            speaker_zones: vec![SavedZone {
                volume: 20.0,
                ..zone(vec![cc(CAST_KITCHEN)])
            }],
            speaker_presets: vec![SavedPreset {
                zones: vec![stored("zone:1", 100.0), stored(presets::FOLDED_ZONE, 70.0)],
                ..saved_preset(&[(cc(CAST_KITCHEN), Some(30.0))])
            }],
            ..Settings::default()
        });
        adapter.poll();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        fake.report(HostEvent::Session {
            attempt: AttemptId(1),
            device: cast_device(CAST_KITCHEN),
            event: SessionEvent::Playing,
        });
        adapter.poll();
        adapter.set_speaker_volume(&cc(CAST_KITCHEN), 20.0);
        let sent = fake.state().volumes.len();

        adapter.recall_preset("preset:1");
        assert_eq!(fake.state().volumes[sent..], [0.3]);
        assert_eq!(adapter.current_preset().as_deref(), Some("preset:1"));
    }

    // covers: S252, S518
    #[test]
    fn a_recall_sends_airplay_speakers_one_level_and_none_to_one_it_switches_off() {
        for in_preset in [true, false] {
            let (mut adapter, fake, kitchen) = airplay_in_a_low_zone();
            let member = if in_preset {
                (ap(&kitchen), Some(30.0))
            } else {
                (key(SPEAKERS), None)
            };
            adapter.presets = vec![Preset {
                zones: vec![presets::PresetZone {
                    id: "zone:1".to_owned(),
                    volume: 100.0,
                }],
                ..saved_preset(&[member]).preset()
            }];
            adapter.recall_preset("preset:1");
            let final_level: &[f64] = if in_preset { &[30.0] } else { &[] };
            assert_eq!(levels_sent(&fake, &kitchen), final_level);
        }
    }

    // covers: S252
    #[test]
    fn an_output_a_recall_switches_on_starts_at_the_preset_master() {
        let mut adapter = adapter();
        adapter.restore(Settings {
            master_volume: 30.0,
            speaker_presets: vec![SavedPreset {
                gains_db: [0.0; audiosync_core::eq::BAND_COUNT],
                ..saved_preset(&[(key(SPEAKERS), None), (key(HEADPHONES), None)])
            }],
            ..Settings::default()
        });
        adapter.poll();
        turn_on(&mut adapter, SPEAKERS);
        assert!(adapter.snapshot().running);

        adapter
            .recall_preset("preset:1")
            .expect("the preset exists");
        let preset_gain = adapter
            .audio
            .playing_params(HEADPHONES)
            .expect("playing")
            .gain;
        let started = adapter.audio.driver().start_gains();
        assert_eq!(
            started.last(),
            Some(&(HEADPHONES.to_owned(), preset_gain)),
            "{started:?}"
        );
    }

    /// The adapter of [`adapter`] with the speakers' own volume, at 70%, as
    /// the master, restored from `saved`.
    fn system_master_adapter(saved: Settings) -> AudioAdapter<MockBackend> {
        let mut adapter = adapter();
        adapter.audio.read_decibels(false);
        adapter.audio.set_default_output(SPEAKERS);
        adapter.audio.set_output_level(SPEAKERS, 0.7);
        adapter.restore(saved);
        adapter.poll();
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        adapter.poll();
        adapter
    }

    // covers: S503
    #[test]
    fn a_preset_saved_on_the_system_volume_has_no_master_and_none_recalls_one() {
        let mut adapter = system_master_adapter(Settings {
            speaker_presets: vec![SavedPreset {
                master_volume: Some(30.0),
                gains_db: [0.0; audiosync_core::eq::BAND_COUNT],
                ..saved_preset(&[(key(SPEAKERS), None), (key(HEADPHONES), None)])
            }],
            ..Settings::default()
        });
        adapter.save_preset("Desk").expect("speakers are on");
        let state = adapter.snapshot();
        assert_eq!(state.master_volume.round(), 70.0);
        let masters: Vec<_> = state.presets.iter().map(|preset| preset.master).collect();
        assert_eq!(masters, [Some(30), None], "the old one keeps its number");
        let saved = adapter.current_settings();
        let kept = saved.speaker_presets[1].master_volume;
        assert_eq!(kept, Some(saved.master_volume), "for an older version");
        adapter
            .recall_preset("preset:1")
            .expect("the preset exists");
        assert_eq!(adapter.snapshot().master_volume.round(), 70.0);
    }

    /// [`airplay_adapter`] with the speakers' own volume, at 70%, as the
    /// master, restored from `saved`.
    fn system_master_airplay_adapter(saved: Settings) -> (AudioAdapter<MockBackend>, FakeAirPlay) {
        system_master_airplay_adapter_at(0.7, saved)
    }

    fn system_master_airplay_adapter_at(
        volume: f64,
        saved: Settings,
    ) -> (AudioAdapter<MockBackend>, FakeAirPlay) {
        let (mut adapter, fake, _kitchen, _study) = airplay_adapter();
        adapter.audio.read_decibels(false);
        adapter.audio.set_default_output(SPEAKERS);
        adapter.audio.set_output_level(SPEAKERS, volume as f32);
        adapter.restore(saved);
        adapter.poll();
        turn_on(&mut adapter, SPEAKERS);
        adapter.poll();
        (adapter, fake)
    }

    // covers: S515
    #[test]
    fn a_speaker_left_off_at_60_keeps_60_when_switched_on_after_a_relaunch() {
        let ids = [key(HEADPHONES), ap(&device(1, "Kitchen", OPEN_TXT))];
        let (mut adapter, _fake) = system_master_airplay_adapter(Settings::default());
        for id in &ids {
            adapter.set_speaker_enabled(id, true);
            adapter.set_speaker_volume(id, 60.0);
            adapter.set_speaker_enabled(id, false);
        }

        let (mut adapter, _fake) = system_master_airplay_adapter(adapter.current_settings());
        let rows = ids.each_ref().map(|id| {
            adapter.set_speaker_enabled(id, true);
            speaker_of(&adapter, id).volume.round()
        });
        assert_eq!(rows, [60.0, 60.0], "the headphones and Kitchen");
    }

    // covers: S252, S515
    #[test]
    fn a_recall_starts_a_network_speaker_at_the_60_the_preset_holds() {
        let kitchen = ap(&device(1, "Kitchen", OPEN_TXT));
        let (mut adapter, _fake) = system_master_airplay_adapter(Settings {
            speaker_zones: vec![zone(Vec::new())],
            speaker_presets: vec![saved_preset(&[
                (key(SPEAKERS), None),
                (kitchen.clone(), Some(60.0)),
            ])],
            ..Settings::default()
        });
        adapter
            .recall_preset("preset:1")
            .expect("the preset exists");
        let row = speaker_of(&adapter, &kitchen);
        assert!(row.enabled);
        assert_eq!(row.own_volume.map(f64::round), Some(60.0));
    }

    /// The rows of the presets in `saved`, by preset, and its masters.
    fn preset_rows(saved: &Settings) -> (Vec<Vec<f64>>, Vec<Option<f64>>) {
        let row = |member: &settings::SavedPresetMember| {
            (member.volume.unwrap_or(-1.0) * 100.0).round() / 100.0
        };
        let presets = saved.speaker_presets.iter();
        presets
            .map(|preset| {
                (
                    preset.members.iter().map(row).collect(),
                    preset.master_volume,
                )
            })
            .unzip()
    }

    /// Settings from before the update at `master`, with a preset saved at
    /// each of `presets`: the default output at 80, the headphones at 40 and
    /// two network speakers at 80 and 30.
    fn settings_with_old_presets(master: f64, presets: &[f64]) -> Settings {
        let members = [
            (key(SPEAKERS), Some(80.0)),
            (key(HEADPHONES), Some(40.0)),
            (ap(&device(1, "Kitchen", OPEN_TXT)), Some(80.0)),
            (ap(&device(2, "Study", OPEN_TXT)), Some(30.0)),
        ];
        let speakers = settings::SavedSpeaker {
            enabled: true,
            volume: 80.0,
            ..settings::SavedSpeaker::default()
        };
        Settings {
            master_volume: master,
            system_master: None,
            outputs: BTreeMap::from([(SPEAKERS.to_owned(), speakers)]),
            speaker_presets: presets
                .iter()
                .enumerate()
                .map(|(index, &saved_at)| SavedPreset {
                    id: format!("preset:{}", index + 1),
                    zones: Vec::new(),
                    master_volume: Some(saved_at),
                    ..saved_preset(&members)
                })
                .collect(),
            ..Settings::default()
        }
    }

    // covers: S516
    #[test]
    fn a_preset_saved_below_the_old_master_gives_up_the_difference_once() {
        let old = settings_with_old_presets(50.0, &[50.0, 25.0, 0.0, 100.0]);
        let (adapter, _fake) = system_master_airplay_adapter(old);
        let saved = adapter.current_settings();
        let (rows, masters) = preset_rows(&saved);
        let kept = [50.0, 25.0, 0.0, 100.0].map(Some);
        assert_eq!(masters, kept, "for an older version");
        assert_eq!(
            rows.iter().map(|rows| &rows[1..]).collect::<Vec<_>>(),
            [
                [40.0, 80.0, 30.0],
                [20.0, 19.79, 0.0],
                [0.0, 0.0, 0.0],
                [40.0, 80.0, 30.0],
            ]
        );
        // The default output's own volume went down for the master and row 80,
        // and past both by the device's steps. Its rows go up by that, though
        // not over 100, so each plays as it did at 70 under its master.
        let now = adapter.snapshot().master_volume;
        let heard = |row: f64| row * now / 100.0;
        let live = speaker_of(&adapter, &key(SPEAKERS)).volume;
        let was = 70.0 * 0.5 * 0.8;
        assert!((was - 1.0..=was).contains(&heard(live)), "{live} at {now}");
        let output = [0, 1, 2, 3].map(|preset| rows[preset][0]);
        assert_eq!([output[0], output[2], output[3]], [live, 0.0, live]);
        let lower = heard(output[1]);
        assert!(
            (lower - 70.0 * 0.25 * 0.8).abs() < 0.1,
            "{output:?} at {now}"
        );

        let (adapter, _fake) = system_master_airplay_adapter(saved);
        assert_eq!(preset_rows(&adapter.current_settings()).0, rows);
    }

    /// The first start after the update from `saved`, on speakers that show
    /// the fold only once the late write comes through.
    fn adapter_in_a_fold(saved: Settings) -> (AudioAdapter<MockBackend>, FakeAirPlay) {
        let (mut adapter, fake, _kitchen, _study) = airplay_adapter();
        adapter.audio.read_decibels(false);
        adapter.audio.set_default_output(SPEAKERS);
        adapter.audio.set_output_level(SPEAKERS, 0.7);
        adapter.audio.delay_volume_writes();
        adapter.restore(saved);
        adapter.poll();
        turn_on(&mut adapter, SPEAKERS);
        adapter.poll();
        assert_eq!(speakers_level(&mut adapter), 0.7, "still as found");
        (adapter, fake)
    }

    fn speakers_level(adapter: &mut AudioAdapter<MockBackend>) -> f32 {
        use crate::audio::controller::Driver;
        let driver = adapter.audio.driver_mut();
        driver.endpoint_volume(SPEAKERS).expect("it reads").level
    }

    fn fold_shows(adapter: &mut AudioAdapter<MockBackend>) {
        while adapter.audio.apply_late_write() {
            adapter.audio.follow_volumes();
        }
        adapter.poll();
        assert!(speakers_level(adapter) < 0.4);
    }

    /// How loud the speakers play, with the computer's volume, in dB.
    fn speakers_db(adapter: &mut AudioAdapter<MockBackend>) -> f64 {
        let level = position_db(f64::from(speakers_level(adapter)) * 100.0);
        let params = adapter.audio.playing_params(SPEAKERS).expect("playing");
        level + 20.0 * f64::from(params.gain).log10()
    }

    /// Settings from before the update at master 50, with the speakers at 80
    /// in a zone at 50 and two presets.
    fn settings_with_a_zone() -> Settings {
        Settings {
            speaker_zones: vec![SavedZone {
                volume: 50.0,
                ..zone(vec![key(SPEAKERS)])
            }],
            ..settings_with_old_presets(50.0, &[50.0, 25.0])
        }
    }

    // covers: S502, S516, S518
    #[test]
    fn what_the_user_sets_before_the_fold_shows_stays_as_loud() {
        type Act = fn(&mut AudioAdapter<MockBackend>);
        let acts: [(&str, Act); 8] = [
            ("nothing", |_| {}),
            ("the row down", |adapter| {
                adapter.set_speaker_volume(&key(SPEAKERS), 10.0);
            }),
            ("the zone down", |adapter| {
                adapter.set_zone_volume("zone:1", 25.0);
            }),
            ("out of the zone", |adapter| {
                adapter.remove_from_zone(&key(SPEAKERS));
            }),
            ("the zone deleted", |adapter| adapter.delete_zone("zone:1")),
            ("a preset recalled", |adapter| {
                adapter.set_speaker_volume(&key(SPEAKERS), 10.0);
                let recalled = adapter.recall_preset("preset:1");
                recalled.expect("the preset exists");
            }),
            ("a quieter preset recalled", |adapter| {
                let recalled = adapter.recall_preset("preset:2");
                recalled.expect("the preset exists");
            }),
            ("out of the zone, then a preset saved", |adapter| {
                adapter.remove_from_zone(&key(SPEAKERS));
                adapter.save_preset("Night").expect("a speaker is on");
            }),
        ];
        for (act, run) in acts {
            let (mut adapter, _fake) = adapter_in_a_fold(settings_with_a_zone());
            run(&mut adapter);
            adapter.poll();
            let heard = speakers_db(&mut adapter);
            let preset = adapter.current_preset();
            fold_shows(&mut adapter);
            let now = speakers_db(&mut adapter);
            assert!((now - heard).abs() < 0.8, "{act}: {now} dB, not {heard}");
            assert_eq!(adapter.current_preset(), preset, "{act}");
            let Some(preset) = preset else { continue };
            adapter.set_speaker_volume(&key(SPEAKERS), 1.0);
            adapter.recall_preset(&preset).expect("the preset exists");
            let now = speakers_db(&mut adapter);
            assert!((now - heard).abs() < 0.8, "{act}: recalled at {now} dB");
        }
    }

    // covers: S502, S506, S516
    #[test]
    fn audiosync_gone_before_the_fold_shows_starts_again_as_loud() {
        type End = fn(&mut AudioAdapter<MockBackend>);
        let ends: [(&str, End); 4] = [
            ("killed", |_| {}),
            ("quit", |adapter| {
                adapter.save_settings();
                adapter.shut_down();
            }),
            ("stopped, then killed", |adapter| {
                adapter.set_speaker_enabled(&key(SPEAKERS), false);
                adapter.poll();
            }),
            ("quit after the row went down", |adapter| {
                adapter.set_speaker_volume(&key(SPEAKERS), 10.0);
                adapter.poll();
                adapter.save_settings();
                adapter.shut_down();
            }),
        ];
        for (end, run) in ends {
            let old = settings_with_old_presets(50.0, &[50.0, 25.0]);
            let (mut adapter, _fake) = adapter_in_a_fold(old);
            let lower = end == "quit after the row went down";
            let before = speakers_db(&mut adapter);
            let heard = if lower {
                let row = speaker_of(&adapter, &key(SPEAKERS)).volume;
                before + position_db(10.0) - position_db(row)
            } else {
                before
            };
            let under = |adapter: &AudioAdapter<MockBackend>| {
                let master = adapter.snapshot().master;
                master.others_under_db.expect("the system volume")
            };
            let others = under(&adapter);
            run(&mut adapter);
            let saved = adapter.current_settings();
            while adapter.audio.apply_late_write() {}
            let level = f64::from(speakers_level(&mut adapter));
            assert!(level < 0.4, "{end}: {level}");

            let (mut next, _fake) = system_master_airplay_adapter_at(level, saved);
            let now = speakers_db(&mut next);
            assert!((now - heard).abs() < 0.8, "{end}: {now} dB, not {heard}");
            let now = under(&next);
            assert!((now - others).abs() <= 1, "{end}: others {now} under");
            for (preset, under) in [("preset:1", 0.0), ("preset:2", -position_db(50.0))] {
                next.recall_preset(preset).expect("the preset exists");
                let now = speakers_db(&mut next);
                let to = before - under;
                assert!((now - to).abs() < 0.8, "{end}: {preset} at {now}, not {to}");
            }
        }
    }

    // covers: S502, S516
    #[test]
    fn a_fold_lost_before_another_outputs_first_one_leaves_the_presets_as_loud() {
        let (mut adapter, _fake, _kitchen, _study) = airplay_adapter();
        adapter.audio.read_decibels(true);
        adapter.audio.set_default_output(SPEAKERS);
        adapter.audio.set_output_level(SPEAKERS, 0.7);
        adapter.audio.set_output_level(HEADPHONES, 0.5);
        adapter.audio.delay_volume_writes();
        adapter.restore(settings_with_old_presets(50.0, &[50.0, 25.0]));
        adapter.poll();
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        adapter.poll();
        adapter.audio.disconnect_output(SPEAKERS);
        // The speakers' write is lost with the plug.
        adapter.audio.delay_volume_writes();
        adapter.audio.set_default_output(HEADPHONES);
        adapter.poll();
        while adapter.audio.apply_late_write() {
            adapter.audio.follow_volumes();
        }
        adapter.poll();
        adapter.audio.connect_output(SPEAKERS, "Speakers");
        adapter.audio.set_output_level(SPEAKERS, 0.7);
        adapter.audio.set_default_output(SPEAKERS);
        adapter.poll();
        for wait in [600, 0] {
            adapter.audio.set_output_level(SPEAKERS, 0.75);
            adapter.audio.follow_volumes();
            adapter.audio.hold_ui_loop(Duration::from_millis(wait));
            adapter.poll();
        }
        let chosen = [75.0, 50.0, 80.0].map(position_db).iter().sum::<f64>();
        let mut heard = vec![("its row", speakers_db(&mut adapter), chosen)];
        for (preset, under) in [("preset:1", 0.0), ("preset:2", -position_db(50.0))] {
            adapter.set_speaker_volume(&key(SPEAKERS), 1.0);
            adapter.recall_preset(preset).expect("the preset exists");
            heard.push((preset, speakers_db(&mut adapter), chosen - under));
        }
        let near = |(_, now, to): &(&str, f64, f64)| (now - to).abs() < 0.8;
        assert!(heard.iter().all(near), "played and chosen: {heard:.2?}");
    }

    // covers: S502
    #[test]
    fn two_speakers_unplugged_before_their_folds_show_are_as_loud_at_the_next_launch() {
        let found = [(SPEAKERS, 0.7), (HEADPHONES, 0.5)];
        let launch = |default: &str, saved: Settings| {
            let (mut adapter, fake, _kitchen, _study) = airplay_adapter();
            adapter.audio.read_decibels(true);
            adapter.audio.set_default_output(default);
            for (id, level) in found {
                adapter.audio.set_output_level(id, level);
            }
            adapter.audio.delay_volume_writes();
            adapter.restore(saved);
            adapter.poll();
            for (id, _) in found {
                turn_on(&mut adapter, id);
            }
            adapter.poll();
            (adapter, fake)
        };
        let heard = |adapter: &mut AudioAdapter<MockBackend>, id: &str| {
            use crate::audio::controller::Driver;
            let volume = adapter.audio.driver_mut().endpoint_volume(id);
            let level = f64::from(volume.expect("it reads").level) * 100.0;
            let gain = adapter.audio.playing_params(id).expect("playing").gain;
            position_db(level) + 20.0 * f64::from(gain).log10()
        };
        let mut wrong = Vec::new();
        for (first, second) in [(SPEAKERS, HEADPHONES), (HEADPHONES, SPEAKERS)] {
            for default in [SPEAKERS, HEADPHONES] {
                let mut old = settings_with_old_presets(50.0, &[50.0]);
                let headphones = settings::SavedSpeaker {
                    enabled: true,
                    volume: 40.0,
                    ..settings::SavedSpeaker::default()
                };
                old.outputs.insert(HEADPHONES.to_owned(), headphones);
                let (mut adapter, _fake) = launch(first, old);
                // Both on one dock: the system goes on to the second, and what
                // was on its way to either is lost.
                adapter.audio.disconnect_output(first);
                adapter.audio.delay_volume_writes();
                adapter.audio.set_default_output(second);
                adapter.poll();
                let folded = speaker_of(&adapter, &key(second)).volume;
                assert_eq!(folded, 100.0, "{second} folds too");
                adapter.audio.disconnect_output(second);
                adapter.audio.delay_volume_writes();
                adapter.poll();

                let (mut next, _fake) = launch(default, adapter.current_settings());
                for (id, chosen) in [
                    (SPEAKERS, [70.0, 80.0, 50.0]),
                    (HEADPHONES, [50.0, 40.0, 50.0]),
                ] {
                    // One that isn't the default output is under the others' gain too.
                    let under = if id == default {
                        0.0
                    } else {
                        position_db(50.0)
                    };
                    let chosen = chosen.map(position_db).iter().sum::<f64>() + under;
                    let now = heard(&mut next, id);
                    if (now - chosen).abs() > 0.8 {
                        wrong.push(format!(
                            "{first} and then {second}, {default} the default at the next launch: \
                             {id} at {now:.2} dB, not {chosen:.2}"
                        ));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    // covers: S502, S516
    #[test]
    fn an_update_takes_only_the_difference_to_the_old_master_out_of_a_preset() {
        // The old master, the computer's volume, the preset's master and its
        // rows after the update.
        let cells = [
            (50.0, 0.0, 50.0, [80.0, 40.0, 80.0, 30.0]),
            (50.0, 0.0, 100.0, [80.0, 40.0, 80.0, 30.0]),
            // 60.2 steps off a network row, more than the second one has.
            (50.0, 0.0, 25.0, [40.0, 20.0, 19.79, 0.0]),
            (50.0, 0.0, 0.0, [0.0; 4]),
            (0.0, 0.0, 50.0, [80.0, 40.0, 80.0, 30.0]),
            (0.0, 0.7, 50.0, [80.0, 40.0, 80.0, 30.0]),
            (0.0, 0.7, 0.0, [0.0; 4]),
        ];
        for (master, volume, saved_at, wanted) in cells {
            let old = settings_with_old_presets(master, &[saved_at]);
            let start = |way: &str, volume, file| {
                let (adapter, _fake) = system_master_airplay_adapter_at(volume, file);
                let cell = format!("{saved_at} under {master}, found at {volume}, {way}");
                assert_eq!(adapter.snapshot().master_volume, 0.0, "{cell}");
                let saved = adapter.current_settings();
                assert_eq!(preset_rows(&saved).0, [wanted], "{cell}");
                saved
            };
            let saved = start("updated", volume, old.clone());
            start("quit before the save", 0.0, old);
            // A recall there sets the preset's master.
            let recalled = Settings {
                master_volume: saved_at,
                ..saved.clone()
            };
            start("started again", 0.0, saved);
            start("recalled in an older version", 0.0, recalled);
        }
    }

    // covers: S516
    #[test]
    fn an_output_that_refuses_the_old_master_of_0_gives_it_up_in_the_presets() {
        let (mut adapter, _fake, _kitchen, _study) = airplay_adapter();
        adapter.audio.read_decibels(false);
        adapter.audio.set_default_output(SPEAKERS);
        adapter.audio.set_output_level(SPEAKERS, 0.7);
        adapter.audio.refuse_volume_writes_to(SPEAKERS, true);
        adapter.restore(settings_with_old_presets(0.0, &[50.0]));
        adapter.poll();
        turn_on(&mut adapter, SPEAKERS);
        adapter.poll();
        assert_eq!(adapter.snapshot().master_volume.round(), 70.0);
        let (rows, _) = preset_rows(&adapter.current_settings());
        assert_eq!(rows, [[40.0, 20.0, 19.79, 0.0]]);
    }

    /// `old` started on speakers at 0.7, with nothing on yet.
    fn updated_at_rest(old: Settings) -> (AudioAdapter<MockBackend>, FakeAirPlay) {
        let (mut adapter, fake, _kitchen, _study) = airplay_adapter();
        adapter.audio.read_decibels(false);
        adapter.audio.set_default_output(SPEAKERS);
        adapter.audio.set_output_level(SPEAKERS, 0.7);
        adapter.audio.set_output_level(HEADPHONES, 0.7);
        adapter.restore(old);
        adapter.poll();
        (adapter, fake)
    }

    // covers: S502, S516
    #[test]
    fn a_preset_picked_on_a_computer_above_0_after_an_old_master_of_0_is_no_louder() {
        // The default output never played here, so nothing lowers it to 0.
        let mut old = settings_with_old_presets(0.0, &[50.0]);
        old.outputs.clear();
        old.speaker_presets[0].members.remove(0);
        let (mut adapter, _fake) = updated_at_rest(old);
        adapter
            .recall_preset("preset:1")
            .expect("the preset exists");
        adapter.poll();
        let kitchen = ap(&device(1, "Kitchen", OPEN_TXT));
        // A network row shows its level rounded down (S290).
        let row = |id: &str| speaker_of(&adapter, id).volume.round();
        assert_eq!([row(&key(HEADPHONES)), row(&kitchen)], [20.0, 19.0]);
        let (rows, _) = preset_rows(&adapter.current_settings());
        assert_eq!(rows, [[20.0, 19.79, 0.0]]);
    }

    // covers: S502, S506, S516
    #[test]
    fn a_default_output_that_moves_after_an_old_master_of_0_plays_no_preset_louder() {
        use crate::audio::controller::Driver;
        for (on, picked_first) in [(false, false), (false, true), (true, false), (true, true)] {
            let (mut adapter, _fake) = updated_at_rest(settings_with_old_presets(0.0, &[50.0]));
            turn_on(&mut adapter, SPEAKERS);
            adapter.poll();
            assert_eq!(speakers_level(&mut adapter), 0.0);
            if on {
                turn_on(&mut adapter, HEADPHONES);
                adapter.set_speaker_volume(&key(HEADPHONES), 40.0);
            }
            if picked_first {
                adapter.set_speaker_enabled(&key(SPEAKERS), false);
                adapter.set_speaker_enabled(&key(HEADPHONES), false);
            }
            adapter.audio.set_default_output(HEADPHONES);
            adapter.poll();
            adapter
                .recall_preset("preset:1")
                .expect("the preset exists");
            adapter.poll();
            let level = adapter.audio.driver_mut().endpoint_volume(HEADPHONES);
            let level = position_db(f64::from(level.expect("it reads").level) * 100.0);
            let params = adapter.audio.playing_params(HEADPHONES).expect("playing");
            let now = level + 20.0 * f64::from(params.gain).log10();
            let saved = [70.0, 40.0, 50.0].map(position_db).iter().sum::<f64>();
            let cell = format!("on {on}, picked at rest {picked_first}");
            assert!((now - saved).abs() < 0.8, "{cell}: {now} dB, not {saved}");
            let (rows, _) = preset_rows(&adapter.current_settings());
            assert_eq!(rows[0][2..], [19.79, 0.0], "{cell}");
        }
    }

    // covers: S506, S516
    #[test]
    fn a_jack_above_0_after_an_old_master_of_0_plays_no_preset_louder() {
        let (mut adapter, _fake) = updated_at_rest(settings_with_old_presets(0.0, &[50.0]));
        let plug = |adapter: &mut AudioAdapter<MockBackend>, factor| {
            let traits = crate::audio::outputs::DeviceTraits {
                form_factor: Some(factor),
                ..crate::audio::outputs::DeviceTraits::default()
            };
            adapter.audio.set_output_traits(SPEAKERS, traits);
        };
        plug(&mut adapter, 1);
        turn_on(&mut adapter, SPEAKERS);
        adapter.poll();
        assert_eq!(speakers_level(&mut adapter), 0.0);
        let rows = |adapter: &AudioAdapter<MockBackend>| {
            let (rows, _) = preset_rows(&adapter.current_settings());
            rows[0].clone()
        };
        assert_eq!(rows(&adapter), [80.0, 40.0, 80.0, 30.0]);
        plug(&mut adapter, 3);
        adapter.audio.set_output_level(SPEAKERS, 0.7);
        adapter.audio.follow_volumes();
        adapter.poll();
        assert_eq!(speakers_level(&mut adapter), 0.7);
        assert_eq!(rows(&adapter), [40.0, 20.0, 19.79, 0.0]);
    }

    // covers: S516
    #[test]
    fn the_presets_from_before_the_update_are_kept_once_as_they_were() {
        let dir = test_dir("adapter-old-presets");
        let path = dir.join(settings::FILE_NAME);
        let copy = dir.join("settings.old-presets.json");
        let start = |log: &DebugLog| {
            let file = SettingsFile::at(path.clone());
            let clock = || "09.41".to_owned();
            let mut adapter = AudioAdapter::with_settings(launch_audio(), clock, log.clone(), file);
            adapter.set_speaker_volume(&key(SPEAKERS), 30.0);
            assert!(adapter.save_settings());
        };
        let write = |settings: &Settings| {
            SettingsFile::at(path.clone())
                .save(settings)
                .expect("written");
            std::fs::read(&path).expect("written")
        };
        let none = DebugLog::default();
        write(&Settings::default());
        start(&none);
        assert!(!copy.exists(), "no preset to fold");

        let old = write(&settings_with_old_presets(50.0, &[25.0]));
        start(&none);
        assert_ne!(std::fs::read(&path).expect("there"), old, "folded");
        assert_eq!(std::fs::read(&copy).expect("kept"), old);

        // An older version in between saves another one.
        write(&settings_with_old_presets(40.0, &[10.0, 20.0]));
        start(&none);
        assert_eq!(std::fs::read(&copy).expect("kept"), old);

        // A folder with something in it can't be replaced.
        std::fs::remove_file(&copy).expect("removed");
        std::fs::create_dir_all(copy.join("full")).expect("made");
        write(&settings_with_old_presets(50.0, &[25.0]));
        let log = DebugLog::new(Some(dir.join(FILE_NAME)));
        start(&log);
        let (saved, _) = SettingsFile::at(path.clone()).load();
        assert_eq!(preset_rows(&saved).0, [[40.0, 20.0, 19.79, 0.0]]);
        assert!(log.flush(TEST_FLUSH));
        let said = read_messages(&dir.join(FILE_NAME));
        let said = said
            .iter()
            .filter(|line| line.starts_with("presets: the ones from before"));
        assert_eq!(said.count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The settings of a first start after the update at `master`, with one
    /// preset from before, and the system volume it left.
    fn updated(master: f64) -> (f64, Settings) {
        let old = settings_with_old_presets(master, &[master]);
        let (adapter, _fake) = system_master_airplay_adapter(old);
        let volume = adapter.snapshot().master_volume / 100.0;
        (volume, adapter.current_settings())
    }

    // covers: S516
    #[test]
    fn a_preset_saved_in_an_older_version_after_the_update_is_folded_too() {
        let (volume, mut saved) = updated(50.0);
        let resaved = settings_with_old_presets(50.0, &[25.0]).speaker_presets;
        saved
            .speaker_presets
            .extend(resaved.into_iter().map(|preset| SavedPreset {
                id: "preset:2".to_owned(),
                ..preset
            }));
        let (adapter, _fake) = system_master_airplay_adapter_at(volume, saved);
        let saved = adapter.current_settings();
        let (rows, _) = preset_rows(&saved);
        let live = speaker_of(&adapter, &key(SPEAKERS)).volume;
        assert_eq!(rows[0], [live, 40.0, 80.0, 30.0], "folded before");
        // No master is on the default output, so it gives up the whole 25.
        assert_eq!(rows[1], [20.0, 20.0, 19.79, 0.0]);
        let (adapter, _fake) = system_master_airplay_adapter_at(volume, saved);
        assert_eq!(preset_rows(&adapter.current_settings()).0, rows, "once");
    }

    // covers: S251, S516
    #[test]
    fn an_older_version_after_this_one_plays_the_others_as_low_as_they_are_now() {
        let (volume, saved) = updated(50.0);
        assert_eq!(saved.master_volume.round(), 50.0);
        let (mut adapter, _fake) = system_master_airplay_adapter_at(volume, saved);
        let under = |saved: &Settings| (-position_db(saved.master_volume)).round() as i32;
        let turned_down = |adapter: &mut AudioAdapter<MockBackend>, volume: f64| {
            adapter.set_master_volume(volume);
            adapter.poll();
            let saved = adapter.current_settings();
            let master = adapter.snapshot().master;
            assert_eq!(master.others_under_db, Some(under(&saved)), "{volume}");
            let copy = saved.system_master.as_ref().and_then(|kept| kept.in_app);
            assert_eq!(copy, Some(saved.master_volume));
            saved.master_volume
        };
        let left = turned_down(&mut adapter, 20.0);
        assert!(left < 50.0, "{left}");

        adapter.save_preset("Night").expect("a speaker is on");
        let lower = turned_down(&mut adapter, 10.0);
        assert!(lower < left);
        let saved = adapter.current_settings();
        let night = saved.speaker_presets.last().expect("saved");
        assert_eq!(night.master_volume, Some(left), "as it was heard");
        let id = night.id.clone();
        let state = adapter.snapshot();
        assert_eq!(state.presets.last().expect("saved").master, None);
        adapter.recall_preset(&id).expect("the preset exists");
        assert_eq!(adapter.snapshot().master_volume.round(), 10.0);

        adapter.set_master_volume(0.0);
        adapter.poll();
        assert_eq!(adapter.current_settings().master_volume, 0.0);
    }

    // covers: S502, S516
    #[test]
    fn an_in_app_master_changed_in_an_older_version_never_makes_a_speaker_louder() {
        let under = |adapter: &AudioAdapter<MockBackend>| {
            let master = adapter.snapshot().master;
            master.others_under_db.expect("the system volume")
        };
        let (volume, saved) = updated(50.0);
        let (adapter, _fake) = system_master_airplay_adapter_at(volume, saved.clone());
        assert_eq!(under(&adapter), 18);
        // Cut there from 50 to 10, or raised to 100.
        for (left, now) in [(10.0, 60), (100.0, 18)] {
            let visited = Settings {
                master_volume: left,
                ..saved.clone()
            };
            let (adapter, _fake) = system_master_airplay_adapter_at(volume, visited);
            assert_eq!(under(&adapter), now, "left at {left}");
            let after = adapter.snapshot().master_volume / 100.0;
            assert!(after < volume, "left at {left}: {after}");
            let saved = adapter.current_settings();
            let (adapter, _fake) = system_master_airplay_adapter_at(after, saved);
            assert_eq!(under(&adapter), now, "once");
        }
    }

    // covers: S516
    #[test]
    fn a_preset_from_master_0_leaves_a_cast_speaker_without_a_volume_off() {
        for (saved_at, stays_on) in [(0.0, false), (10.0, true)] {
            let (mut adapter, _fake) = cast_adapter();
            let members = [(key(SPEAKERS), Some(40.0)), (cc(CAST_KITCHEN), None)];
            adapter.restore(Settings {
                master_volume: 30.0,
                system_master: None,
                speaker_presets: vec![SavedPreset {
                    zones: Vec::new(),
                    master_volume: Some(saved_at),
                    ..saved_preset(&members)
                }],
                ..Settings::default()
            });
            adapter.poll();
            adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
            adapter
                .recall_preset("preset:1")
                .expect("the preset exists");
            assert!(speaker_of(&adapter, &key(SPEAKERS)).enabled);
            let kitchen = speaker_of(&adapter, &cc(CAST_KITCHEN));
            assert_eq!(kitchen.enabled, stays_on, "saved at {saved_at}");
        }
    }

    // covers: S507
    #[test]
    fn the_first_start_after_the_update_says_once_that_the_number_is_lower() {
        let old = Settings {
            master_volume: 27.0,
            system_master: None,
            ..Settings::default()
        };
        let mut adapter = system_master_adapter(old);
        let notices = |adapter: &AudioAdapter<MockBackend>| {
            let state = adapter.snapshot();
            state
                .notices
                .into_iter()
                .filter(|notice| matches!(notice.message, NoticeMessage::MasterLowerNumber { .. }))
                .collect::<Vec<_>>()
        };
        let shown = notices(&adapter);
        let now = adapter.snapshot().master_volume.round() as i32;
        assert_eq!(
            shown.iter().map(|n| &n.message).collect::<Vec<_>>(),
            [&NoticeMessage::MasterLowerNumber { before: 27, now }]
        );
        assert!(now < 27, "{now}");
        adapter.dismiss_notice(shown[0].id);
        adapter.poll();
        assert!(notices(&adapter).is_empty());
        let saved = adapter.current_settings();
        assert_eq!(saved.master_volume.round(), 27.0, "as the others play");
        assert!(
            saved
                .system_master
                .is_some_and(|master| master.notice_shown)
        );
    }

    // covers: S507
    #[test]
    fn a_lower_volume_that_reads_the_same_number_brings_no_notice_up() {
        let mut adapter = adapter();
        adapter.audio.read_decibels(false);
        adapter.audio.set_default_output(SPEAKERS);
        adapter.audio.set_output_level(SPEAKERS, 1.0);
        adapter.restore(Settings {
            master_volume: 40.0,
            system_master: None,
            ..Settings::default()
        });
        adapter.poll();
        adapter.set_speaker_volume(&key(SPEAKERS), 100.0);
        turn_on(&mut adapter, SPEAKERS);
        turn_on(&mut adapter, HEADPHONES);
        adapter.poll();
        let now = adapter.snapshot().master_volume;
        assert_eq!(now.round(), 40.0, "the speakers went down from 100");
        let shown = messages(&adapter);
        let twice = NoticeMessage::MasterLowerNumber {
            before: 40,
            now: 40,
        };
        assert!(!shown.contains(&twice), "{shown:?}");
    }

    // covers: S515
    #[test]
    fn an_output_known_before_the_update_is_switched_on_again_at_its_row_60() {
        // An output that is off at row 60 has no entry of its own in the file.
        let file = serde_json::json!({
            "version": 3,
            "master_volume": 27,
            "speaker_names": { "lc:headphones": "Sofa" },
            "local_volumes": {
                "remembered": { "headphones": 0.5 },
                "left": { "headphones": 0.5 },
            },
        });
        let mut adapter = adapter();
        adapter.audio.read_decibels(false);
        adapter.audio.set_default_output(SPEAKERS);
        adapter.audio.set_output_level(SPEAKERS, 0.7);
        adapter.audio.set_output_level(HEADPHONES, 0.5);
        adapter.restore(Settings::from_json(&file.to_string()).expect("read").0);
        adapter.poll();
        turn_on(&mut adapter, SPEAKERS);
        adapter.poll();
        turn_on(&mut adapter, HEADPHONES);
        adapter.poll();
        let headphones = speaker_of(&adapter, &key(HEADPHONES));
        assert_eq!(headphones.name, "Sofa");
        assert_eq!(headphones.volume, 60.0);
    }

    // covers: S515
    #[test]
    fn an_airplay_speaker_known_before_the_update_is_switched_on_again_at_its_row_60() {
        let (mut adapter, _fake, kitchen, _study) = airplay_adapter();
        // A speaker that is off at row 60 has no entry of its own in the file.
        let mut file = serde_json::json!({ "version": 3, "master_volume": 27 });
        file["speaker_names"][ap(&kitchen)] = "Sofa".into();
        adapter.audio.read_decibels(false);
        adapter.audio.set_default_output(SPEAKERS);
        adapter.audio.set_output_level(SPEAKERS, 0.7);
        adapter.restore(Settings::from_json(&file.to_string()).expect("read").0);
        adapter.poll();
        turn_on(&mut adapter, SPEAKERS);
        adapter.poll();
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        adapter.poll();
        let sofa = speaker_of(&adapter, &ap(&kitchen));
        assert_eq!(sofa.name, "Sofa");
        assert!(sofa.enabled);
        assert_eq!(sofa.volume, 60.0);
    }

    // covers: S515
    #[test]
    fn an_output_the_old_file_only_names_keeps_60_though_it_was_unplugged_at_the_update() {
        let member = key(HEADPHONES);
        let zone = serde_json::json!({ "id": "zone:1", "name": "Den", "members": [member] });
        let preset = serde_json::json!({
            "id": "preset:1", "name": "Evening", "gains_db": [0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            "members": [{ "key": member, "volume": 60 }],
        });
        let hidden = serde_json::json!({ "key": member, "name": "Headphones", "kind": "Output" });
        for (field, value) in [
            (
                "speaker_names",
                serde_json::json!({ "lc:headphones": "Sofa" }),
            ),
            ("auto_connect", serde_json::json!([member])),
            ("hidden_speakers", serde_json::json!([hidden])),
            ("groups", serde_json::json!([zone])),
            ("speaker_zones", serde_json::json!([zone])),
            ("speaker_presets", serde_json::json!([preset])),
            (
                "local_volumes",
                serde_json::json!({ "remembered": { "headphones": 0.5 } }),
            ),
        ] {
            let mut file = serde_json::json!({
                "version": 3, "master_volume": 27,
                "speaker_zones_migrated": true, "speaker_presets_migrated": true,
            });
            file[field] = value;
            let mut audio = MockBackend::empty();
            audio.connect_output(SPEAKERS, "Speakers");
            let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
            adapter.audio.read_decibels(false);
            adapter.audio.set_default_output(SPEAKERS);
            adapter.audio.set_output_level(SPEAKERS, 0.7);
            adapter.restore(Settings::from_json(&file.to_string()).expect("read").0);
            adapter.poll();
            turn_on(&mut adapter, SPEAKERS);
            adapter.poll();
            adapter.audio.connect_output(HEADPHONES, "Headphones");
            adapter.poll();
            adapter.unhide_speaker(&member);
            turn_on(&mut adapter, HEADPHONES);
            assert_eq!(speaker_of(&adapter, &member).volume, 60.0, "{field}");
        }
    }

    // covers: S515
    #[test]
    fn on_an_updated_install_an_unknown_speaker_starts_at_60_at_every_launch() {
        let ids = [
            key(HEADPHONES),
            ap(&device(1, "Kitchen", OPEN_TXT)),
            key("late"),
        ];
        let older = Settings::from_json(r#"{"version": 3, "master_volume": 27}"#);
        // The first launch lists no AirPlay speaker.
        let mut first = adapter();
        first.restore(older.expect("read").0);
        let saved = Settings::from_json(&first.current_settings().to_json());

        let (mut adapter, _fake) = system_master_airplay_adapter(saved.expect("read").0);
        // Under full, so that a new speaker's row is above 60.
        adapter.audio.set_output_level(SPEAKERS, 0.2);
        adapter.audio.connect_output("late", "Late");
        adapter.poll();
        let rows = ids.each_ref().map(|id| {
            adapter.set_speaker_enabled(id, true);
            speaker_of(&adapter, id).volume
        });
        assert_eq!(rows, [60.0; 3], "the headphones, Kitchen and Late");
    }

    // covers: S384, S515
    #[test]
    fn a_usb_speaker_left_off_at_60_isnt_new_in_another_port() {
        // Met in an earlier run, with nothing else set.
        let mut adapter = system_master_adapter(Settings {
            met_speakers: Some(BTreeSet::from([key(DAC_PORT_1)])),
            ..Settings::default()
        });
        // Under full, so that a new speaker's row is above 60.
        adapter.audio.set_output_level(SPEAKERS, 0.2);
        plug_dac(&mut adapter, DAC_PORT_1);
        unplug(&mut adapter, DAC_PORT_1);
        plug_dac(&mut adapter, DAC_PORT_2);
        turn_on(&mut adapter, DAC_PORT_2);
        assert_eq!(speaker_of(&adapter, &key(DAC_PORT_2)).volume, 60.0);
    }

    // covers: S515
    #[test]
    fn after_a_damaged_settings_file_an_unknown_speaker_starts_at_60() {
        let dir = test_dir("adapter-damaged-settings-first-row");
        let path = dir.join(settings::FILE_NAME);
        std::fs::write(&path, "").expect("written");
        let mut audio = launch_audio();
        audio.read_decibels(false);
        audio.set_default_output(SPEAKERS);
        // Under full, so that a new speaker's row is above 60.
        audio.set_output_level(SPEAKERS, 0.2);
        let mut adapter = launch(audio, &path);
        adapter.poll();
        turn_on(&mut adapter, SPEAKERS);
        adapter.poll();
        turn_on(&mut adapter, HEADPHONES);
        assert_eq!(speaker_of(&adapter, &key(HEADPHONES)).volume, 60.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S515
    #[test]
    fn an_airplay_speaker_on_at_quit_comes_back_on_at_its_volume() {
        let fake = FakeAirPlay::new();
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let dir = test_dir("adapter-airplay-on-at-quit");
        let path = dir.join(settings::FILE_NAME);
        let relaunch = |fake: &FakeAirPlay| {
            let mut audio = launch_audio();
            audio.set_airplay(fake.link(), None);
            fake.appear(&kitchen);
            let mut adapter = launch(audio, &path);
            adapter.poll();
            adapter
        };
        let mut adapter = relaunch(&fake);
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        adapter.set_speaker_volume(&ap(&kitchen), 25.0);
        assert!(adapter.save_settings());
        adapter.shut_down();

        let adapter = relaunch(&FakeAirPlay::new());
        let row = speaker_of(&adapter, &ap(&kitchen));
        assert!(row.enabled, "on, as at quit");
        assert_eq!(row.own_volume, Some(25.0));
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S252
    #[test]
    fn an_output_a_recall_switches_on_starts_at_its_preset_volume() {
        let mut adapter = adapter();
        adapter.restore(Settings {
            speaker_presets: vec![SavedPreset {
                gains_db: [0.0; audiosync_core::eq::BAND_COUNT],
                ..saved_preset(&[(key(SPEAKERS), None), (key(HEADPHONES), Some(20.0))])
            }],
            ..Settings::default()
        });
        adapter.poll();
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_volume(&key(HEADPHONES), 90.0);

        adapter
            .recall_preset("preset:1")
            .expect("the preset exists");
        let preset_gain = adapter
            .audio
            .playing_params(HEADPHONES)
            .expect("playing")
            .gain;
        let first_gain = adapter.audio.driver().start_gains().last().cloned();
        assert_eq!(first_gain, Some((HEADPHONES.to_owned(), preset_gain)));
    }

    // covers: S252
    #[test]
    fn a_recall_never_unmutes_an_output_muted_in_the_system() {
        use crate::audio::mock::VolumeWrite;
        for on_before in [false, true] {
            let mut adapter = adapter();
            adapter.restore(Settings {
                speaker_zones: vec![zone(Vec::new())],
                speaker_presets: vec![saved_preset(&[(key(HEADPHONES), Some(20.0))])],
                ..Settings::default()
            });
            adapter.poll();
            if on_before {
                turn_on(&mut adapter, HEADPHONES);
            }
            adapter.audio_mut().mute_output(HEADPHONES, true);
            adapter.poll();
            adapter.recall_preset("preset:1");
            adapter.poll();
            assert_eq!(speaker_of(&adapter, &key(HEADPHONES)).volume, 20.0);
            let writes = adapter.audio_mut().volume_record().writes();
            let unmutes = writes
                .iter()
                .any(|write| matches!(write, VolumeWrite::Unmute { .. }));
            assert!(!unmutes, "on before {on_before}: {writes:?}");
        }
    }

    // covers: S252, S253
    #[test]
    fn a_recalled_preset_is_current() {
        let (mut adapter, _fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![key(SPEAKERS)])],
            speaker_presets: vec![saved_preset(&[
                (key(SPEAKERS), Some(35.0)),
                (cc(CAST_KITCHEN), None),
            ])],
            equalizer: SavedEqualizer {
                enabled: true,
                preamp_db: -3.0,
                gains_db: vec![0.0; audiosync_core::eq::BAND_COUNT],
            },
            ..Settings::default()
        });
        adapter.poll();
        turn_on(&mut adapter, HEADPHONES);
        adapter.set_speaker_enabled(&cc(CAST_LIVING), true);
        assert_eq!(adapter.current_preset(), None);

        let left = adapter
            .recall_preset("preset:1")
            .expect("the preset exists");
        assert!(left.is_empty(), "{left:?}");
        let state = adapter.snapshot();
        assert!(state.running);
        assert!(enabled(&adapter, SPEAKERS) && !enabled(&adapter, HEADPHONES));
        assert!(state.speaker(&cc(CAST_KITCHEN)).unwrap().enabled);
        assert!(
            !state.speaker(&cc(CAST_LIVING)).unwrap().enabled,
            "a Cast speaker outside the preset goes off"
        );
        assert_eq!(
            (
                state.equalizer.enabled,
                state.equalizer.preamp_db,
                state.equalizer.gains_db
            ),
            (true, -3.0, [2.0; audiosync_core::eq::BAND_COUNT]),
            "the preamp and the switch stay"
        );
        assert_eq!(adapter.current_preset().as_deref(), Some("preset:1"));

        adapter.set_equalizer(EqSettings {
            enabled: false,
            preamp_db: 4.0,
            gains_db: [2.0; audiosync_core::eq::BAND_COUNT],
        });
        assert_eq!(
            adapter.current_preset().as_deref(),
            Some("preset:1"),
            "the preamp and the switch never break the match"
        );
        adapter.set_speaker_volume(&key(SPEAKERS), 36.0);
        assert_eq!(adapter.current_preset(), None, "a slider breaks it");
        adapter.set_speaker_volume(&key(SPEAKERS), 35.0);
        assert_eq!(adapter.current_preset().as_deref(), Some("preset:1"));
        turn_on(&mut adapter, HEADPHONES);
        assert_eq!(adapter.current_preset(), None, "a switch breaks it");
    }

    fn preset_notices(adapter: &AudioAdapter<MockBackend>) -> Vec<NoticeMessage> {
        messages(adapter)
            .into_iter()
            .filter(|message| matches!(message, NoticeMessage::PresetLeftOff { .. }))
            .collect()
    }

    fn left_off_notice(preset: &str, left_off: &[(&str, PresetLeftOff)]) -> NoticeMessage {
        NoticeMessage::PresetLeftOff {
            preset: preset.to_owned(),
            left_off: left_off
                .iter()
                .map(|(name, reason)| ((*name).to_owned(), reason.clone()))
                .collect(),
            nothing_changed: false,
        }
    }

    /// Built-in, Speakers and Headphones, with the example zone over
    /// Speakers and `presets`.
    fn preset_adapter(presets: Vec<SavedPreset>) -> AudioAdapter<MockBackend> {
        let mut audio = MockBackend::empty();
        audio.connect_output_as("builtin", "Built-in", OutputKind::BuiltIn);
        audio.connect_output(SPEAKERS, "Speakers");
        audio.connect_output(HEADPHONES, "Headphones");
        let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        adapter.restore(Settings {
            speaker_zones: vec![zone(vec![key(SPEAKERS)])],
            speaker_presets: presets,
            ..Settings::default()
        });
        adapter.poll();
        turn_on(&mut adapter, "builtin");
        adapter
    }

    // covers: S257, S265
    #[test]
    fn a_phone_recall_posts_the_preset_notice_but_not_for_a_member_kept_off() {
        let mut adapter = preset_adapter(vec![saved_preset(&[
            (key(SPEAKERS), None),
            (key(HEADPHONES), None),
            (key("late"), None),
        ])]);
        Backend::recall_preset_from_phone(&mut adapter, "preset:1", &[key(HEADPHONES)]);
        assert_eq!(
            preset_notices(&adapter),
            [left_off_notice("Evening", &[("", PresetLeftOff::NotFound)])],
            "the member that asks for a code has its own notice instead"
        );
        assert!(enabled(&adapter, SPEAKERS));
        assert!(!enabled(&adapter, HEADPHONES));
    }

    // covers: S228, S265
    #[test]
    fn a_recall_names_an_unplugged_member_by_its_last_listed_name() {
        let mut adapter = preset_adapter(vec![saved_preset(&[
            (key(SPEAKERS), None),
            (key(HEADPHONES), None),
        ])]);
        adapter.audio.disconnect_output(HEADPHONES);
        adapter.poll();
        adapter.recall_preset("preset:1");
        assert_eq!(
            preset_notices(&adapter),
            [left_off_notice(
                "Evening",
                &[("Headphones", PresetLeftOff::NotFound)]
            )]
        );
    }

    // covers: S228, S265
    #[test]
    fn a_recall_names_a_gone_cast_member_by_its_last_listed_name() {
        let (mut adapter, fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_presets: vec![saved_preset(&[
                (key(SPEAKERS), None),
                (cc(CAST_KITCHEN), None),
            ])],
            ..Settings::default()
        });
        adapter.poll();
        fake.withdraw(CAST_KITCHEN, "Kitchen");
        adapter.poll();
        adapter.recall_preset("preset:1");
        assert_eq!(
            preset_notices(&adapter),
            [left_off_notice(
                "Evening",
                &[("Kitchen", PresetLeftOff::NotFound)]
            )]
        );
    }

    // covers: S265
    #[test]
    fn the_preset_notice_follows_its_preset_and_goes_once_it_plays_in_full() {
        let mut adapter = preset_adapter(vec![saved_preset(&[
            (key(HEADPHONES), Some(40.0)),
            (key("late"), None),
        ])]);
        adapter.recall_preset("preset:1");
        assert_eq!(
            preset_notices(&adapter),
            [left_off_notice("Evening", &[("", PresetLeftOff::NotFound)])]
        );

        Backend::rename_preset(&mut adapter, "preset:1", "Night");
        assert_eq!(
            preset_notices(&adapter),
            [left_off_notice("Night", &[("", PresetLeftOff::NotFound)])],
            "the notice follows the new name in place"
        );

        adapter.audio.connect_output("late", "Late");
        adapter.poll();
        turn_on(&mut adapter, "late");
        adapter.poll();
        assert_eq!(adapter.current_preset().as_deref(), Some("preset:1"));
        assert!(
            preset_notices(&adapter).is_empty(),
            "the preset plays in full, so the notice goes"
        );
    }

    // covers: S262, S265
    #[test]
    fn deleting_the_preset_takes_its_notice_down_and_a_full_recall_clears_it() {
        let mut full = saved_preset(&[(key(SPEAKERS), None)]);
        full.id = "preset:2".to_owned();
        full.name = "Day".to_owned();
        let mut adapter = preset_adapter(vec![
            saved_preset(&[(key(HEADPHONES), None), (key("gone"), None)]),
            full,
        ]);
        adapter.recall_preset("preset:1");
        assert_eq!(preset_notices(&adapter).len(), 1);
        adapter.recall_preset("preset:2");
        assert!(
            preset_notices(&adapter).is_empty(),
            "a full recall clears it"
        );

        adapter.recall_preset("preset:1");
        assert_eq!(preset_notices(&adapter).len(), 1);
        Backend::delete_preset(&mut adapter, "preset:2");
        assert_eq!(preset_notices(&adapter).len(), 1, "another preset's delete");
        Backend::delete_preset(&mut adapter, "preset:1");
        assert!(preset_notices(&adapter).is_empty());
    }

    // covers: S251, S262
    #[test]
    fn save_and_update_capture_what_plays_and_need_a_speaker_on() {
        let mut adapter = preset_adapter(Vec::new());
        adapter.set_speaker_enabled(&key("builtin"), false);
        assert_eq!(
            Backend::save_preset(&mut adapter, "Evening"),
            Err(PresetError::NoSpeakerOn)
        );
        turn_on(&mut adapter, HEADPHONES);
        Backend::save_preset(&mut adapter, "Evening").expect("saved");
        let state = adapter.snapshot();
        assert_eq!(state.presets.len(), 1);
        assert_eq!(state.current_preset.as_deref(), Some("preset:1"));
        assert_eq!(adapter.presets[0].members.len(), 1, "Headphones only");

        turn_on(&mut adapter, SPEAKERS);
        assert_eq!(adapter.current_preset(), None);
        Backend::update_preset(&mut adapter, "preset:1").expect("updated");
        assert_eq!(adapter.presets[0].id, "preset:1");
        assert_eq!(adapter.presets[0].name, "Evening");
        assert_eq!(adapter.presets[0].members.len(), 2);
        assert_eq!(adapter.current_preset().as_deref(), Some("preset:1"));
    }

    /// The Presets rows name the preset recalled, saved or updated last
    /// until it is deleted, whatever changes after, as the Mac's do.
    // covers: S264
    #[test]
    fn the_preset_picked_last_stays_named_until_it_is_deleted() {
        let mut adapter = preset_adapter(vec![saved_preset(&[(key(SPEAKERS), None)])]);
        assert_eq!(adapter.snapshot().picked_preset, None);
        adapter.recall_preset("preset:1");
        adapter.set_speaker_volume(&key(SPEAKERS), 36.0);
        turn_on(&mut adapter, HEADPHONES);
        assert_eq!(adapter.current_preset(), None);
        assert_eq!(
            adapter.snapshot().picked_preset.as_deref(),
            Some("preset:1"),
            "a change keeps the name"
        );
        Backend::save_preset(&mut adapter, "Evening").expect("saved");
        assert_eq!(
            adapter.snapshot().picked_preset.as_deref(),
            Some("preset:2")
        );
        Backend::update_preset(&mut adapter, "preset:1").expect("updated");
        assert_eq!(
            adapter.snapshot().picked_preset.as_deref(),
            Some("preset:1")
        );
        Backend::delete_preset(&mut adapter, "preset:2");
        assert_eq!(
            adapter.snapshot().picked_preset.as_deref(),
            Some("preset:1")
        );
        Backend::delete_preset(&mut adapter, "preset:1");
        assert_eq!(adapter.snapshot().picked_preset, None);
    }

    /// A settings file as 0.9.5 saves it, in a folder of its own: Evening and
    /// Late hold the same, Desk another speaker and Both the two of them.
    fn file_with_presets(name: &str) -> std::path::PathBuf {
        let speakers = (key(SPEAKERS), Some(35.0));
        let headphones = (key(HEADPHONES), None);
        let presets = [
            ("preset:1", "Evening", vec![speakers.clone()]),
            ("preset:2", "Late", vec![speakers.clone()]),
            ("preset:3", "Desk", vec![headphones.clone()]),
            ("preset:4", "Both", vec![speakers, headphones]),
        ];
        let settings = Settings {
            speaker_zones: vec![zone(vec![key(SPEAKERS)])],
            speaker_presets: presets
                .into_iter()
                .map(|(id, name, members)| SavedPreset {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    ..saved_preset(&members)
                })
                .collect(),
            last_preset_id: 4,
            ..Settings::default()
        };
        let path = test_dir(name).join(settings::FILE_NAME);
        SettingsFile::at(path.clone())
            .save(&settings)
            .expect("saved");
        path
    }

    /// AudioSync opened on the settings in `file`, its outputs listed.
    fn opened(file: &std::path::Path) -> AudioAdapter<MockBackend> {
        let mut adapter = launch(launch_audio(), file);
        adapter.poll();
        adapter
    }

    /// The preset the Presets rows name, and the one with the check.
    fn preset_marks(adapter: &AudioAdapter<MockBackend>) -> (Option<String>, Option<String>) {
        let state = adapter.snapshot();
        (state.picked_preset, state.current_preset)
    }

    // covers: S259, S264
    #[test]
    fn a_picked_preset_is_named_again_after_a_quit_and_a_start() {
        type Act = fn(&mut AudioAdapter<MockBackend>);
        let acts: [(&str, &str, Act); 5] = [
            ("picked", "preset:2", |adapter| {
                adapter.recall_preset("preset:2").expect("there");
            }),
            ("a level changed", "preset:2", |adapter| {
                adapter.set_speaker_volume(&key(SPEAKERS), 36.0);
            }),
            ("another preset's speaker instead", "preset:2", |adapter| {
                adapter.set_speaker_enabled(&key(SPEAKERS), false);
                turn_on(adapter, HEADPHONES);
            }),
            ("updated", "preset:1", |adapter| {
                Backend::update_preset(adapter, "preset:1").expect("a speaker is on");
            }),
            ("saved", "preset:5", |adapter| {
                Backend::save_preset(adapter, "Night").expect("a speaker is on");
            }),
        ];
        let path = file_with_presets("adapter-pick-after-quit");
        let mut adapter = opened(&path);
        assert_eq!(adapter.snapshot().picked_preset, None, "none picked yet");
        for (act, picked, run) in acts {
            run(&mut adapter);
            let said = preset_marks(&adapter);
            assert_eq!(said.0.as_deref(), Some(picked), "{act}");
            adapter.save_settings();
            adapter = opened(&path);
            assert_eq!(preset_marks(&adapter), said, "{act}, then a quit");
        }
        let _ = std::fs::remove_dir_all(path.parent().expect("a folder"));
    }

    // covers: S264
    #[test]
    fn a_start_with_a_picked_preset_applies_and_writes_nothing() {
        let path = file_with_presets("adapter-pick-applies-nothing");
        let mut adapter = opened(&path);
        adapter.recall_preset("preset:1").expect("there");
        adapter.set_speaker_volume(&key(SPEAKERS), 62.0);
        turn_on(&mut adapter, HEADPHONES);
        adapter.set_equalizer(EqSettings::default());
        adapter.save_settings();
        // What any start writes about the outputs it finds.
        opened(&path).save_settings();
        let saved = std::fs::read_to_string(&path).expect("saved");

        let mut adapter = opened(&path);
        let state = adapter.snapshot();
        assert_eq!(state.picked_preset.as_deref(), Some("preset:1"));
        assert!(!state.running, "nothing starts");
        assert_eq!(speaker_of(&adapter, &key(SPEAKERS)).volume, 62.0);
        assert!(enabled(&adapter, SPEAKERS) && enabled(&adapter, HEADPHONES));
        assert_eq!(state.equalizer, EqSettings::default());
        assert!(preset_notices(&adapter).is_empty());
        for _ in 0..3 {
            adapter.poll();
        }
        adapter.save_settings();
        assert_eq!(std::fs::read_to_string(&path).expect("kept"), saved);
        let _ = std::fs::remove_dir_all(path.parent().expect("a folder"));
    }

    // covers: S264
    #[test]
    fn a_deleted_presets_pick_stays_forgotten_after_a_quit() {
        let path = file_with_presets("adapter-pick-deleted");
        let mut adapter = opened(&path);
        adapter.recall_preset("preset:2").expect("there");
        adapter.poll();
        Backend::delete_preset(&mut adapter, "preset:2");
        adapter.save_settings();
        let saved = std::fs::read_to_string(&path).expect("saved");
        assert!(!saved.contains("picked_preset"), "{saved}");
        assert_eq!(opened(&path).snapshot().picked_preset, None);
        let _ = std::fs::remove_dir_all(path.parent().expect("a folder"));
    }

    // covers: S264
    #[test]
    fn a_file_without_a_pick_or_with_one_no_preset_has_names_none() {
        let path = file_with_presets("adapter-pick-unknown");
        opened(&path).save_settings();
        let older = std::fs::read_to_string(&path).expect("saved");
        assert!(!older.contains("picked_preset"), "{older}");
        let mut adapter = opened(&path);
        assert_eq!(adapter.snapshot().picked_preset, None);
        adapter.save_settings();
        assert_eq!(std::fs::read_to_string(&path).expect("kept"), older);

        for pick in [serde_json::json!("preset:9"), serde_json::json!(7)] {
            let mut stored: serde_json::Value = serde_json::from_str(&older).expect("JSON");
            stored["picked_preset"] = pick.clone();
            std::fs::write(&path, stored.to_string()).expect("written");
            let adapter = opened(&path);
            assert_eq!(preset_marks(&adapter), (None, None), "{pick}");
            assert_eq!(adapter.snapshot().presets.len(), 4, "{pick}");
        }
        let _ = std::fs::remove_dir_all(path.parent().expect("a folder"));
    }

    /// As the Mac's `PresetInUse`.
    // covers: S253, S264
    #[test]
    fn the_check_stays_with_the_picked_preset_while_one_of_its_speakers_is_on() {
        let path = file_with_presets("adapter-pick-in-use");
        let mut adapter = opened(&path);
        adapter.recall_preset("preset:2").expect("there");
        let current = |adapter: &AudioAdapter<MockBackend>| {
            let (picked, current) = preset_marks(adapter);
            assert_eq!(picked.as_deref(), Some("preset:2"));
            current
        };
        assert_eq!(
            current(&adapter).as_deref(),
            Some("preset:2"),
            "of two alike, the one picked"
        );
        turn_on(&mut adapter, HEADPHONES);
        assert_eq!(current(&adapter), None, "Late, changed, not Both");
        adapter.set_speaker_enabled(&key(SPEAKERS), false);
        assert_eq!(
            current(&adapter).as_deref(),
            Some("preset:3"),
            "none of Late's speakers is on"
        );
        let _ = std::fs::remove_dir_all(path.parent().expect("a folder"));
    }

    // covers: S264
    #[test]
    fn a_picked_preset_with_all_its_speakers_off_leaves_the_check_to_the_one_that_plays() {
        let path = file_with_presets("adapter-pick-let-go");
        let mut adapter = opened(&path);
        adapter.recall_preset("preset:4").expect("there");
        let marks = |picked: &str, current: Option<&str>| {
            (Some(picked.to_owned()), current.map(str::to_owned))
        };
        assert_eq!(preset_marks(&adapter), marks("preset:4", Some("preset:4")));
        for id in [SPEAKERS, HEADPHONES] {
            adapter.set_speaker_enabled(&key(id), false);
            assert_eq!(preset_marks(&adapter), marks("preset:4", None), "{id} off");
        }
        turn_on(&mut adapter, HEADPHONES);
        assert_eq!(preset_marks(&adapter), marks("preset:4", Some("preset:3")));
        let _ = std::fs::remove_dir_all(path.parent().expect("a folder"));
    }

    // covers: S264
    #[test]
    fn a_start_gives_the_check_to_the_saved_pick_until_its_speakers_are_off() {
        let path = file_with_presets("adapter-pick-at-start");
        let mut adapter = opened(&path);
        adapter.recall_preset("preset:2").expect("there");
        adapter.save_settings();
        let mut adapter = opened(&path);
        let current = |adapter: &AudioAdapter<MockBackend>| {
            let (picked, current) = preset_marks(adapter);
            assert_eq!(picked.as_deref(), Some("preset:2"));
            current
        };
        assert_eq!(current(&adapter).as_deref(), Some("preset:2"));
        adapter.set_speaker_enabled(&key(SPEAKERS), false);
        assert_eq!(current(&adapter), None);
        turn_on(&mut adapter, SPEAKERS);
        assert_eq!(
            current(&adapter).as_deref(),
            Some("preset:1"),
            "of two alike, the first in the list"
        );
        let _ = std::fs::remove_dir_all(path.parent().expect("a folder"));
    }

    // covers: S251
    #[test]
    fn a_preset_name_is_cut_to_the_stored_limit_at_save_and_rename() {
        let mut adapter = preset_adapter(Vec::new());
        turn_on(&mut adapter, HEADPHONES);
        Backend::save_preset(&mut adapter, &"é".repeat(settings::MAX_TEXT)).expect("saved");
        let saved = adapter.presets[0].name.clone();
        assert!(saved.len() <= settings::MAX_TEXT && saved.chars().all(|c| c == 'é'));
        Backend::rename_preset(&mut adapter, "preset:1", &"ü".repeat(settings::MAX_TEXT));
        let renamed = adapter.presets[0].name.clone();
        assert!(renamed.len() <= settings::MAX_TEXT && renamed.starts_with('ü'));
    }

    /// Built-in, Speakers and Headphones with Built-in and Speakers on, read
    /// from a settings file whose one preset holds Headphones alone, with or
    /// without the mark of a preset saved since the reference output became a
    /// member (spec S252).
    fn headphones_preset_adapter(marked: bool) -> AudioAdapter<MockBackend> {
        let file = Settings {
            speaker_presets: vec![saved_preset(&[(key(HEADPHONES), None)])],
            ..Settings::default()
        };
        let mut json: serde_json::Value = serde_json::from_str(&file.to_json()).unwrap();
        let preset = json["speaker_presets"][0].as_object_mut().unwrap();
        preset.remove("reference_member");
        if marked {
            preset.insert("reference_member".to_owned(), true.into());
        }
        let mut adapter = preset_adapter(Vec::new());
        adapter.restore(Settings::from_json(&json.to_string()).unwrap().0);
        turn_on(&mut adapter, "builtin");
        turn_on(&mut adapter, SPEAKERS);
        adapter
    }

    fn first_preset_marked(adapter: &AudioAdapter<MockBackend>) -> bool {
        let json: serde_json::Value =
            serde_json::from_str(&adapter.current_settings().to_json()).unwrap();
        json["speaker_presets"][0]["reference_member"] == true
    }

    // covers: S252
    #[test]
    fn a_recall_switches_the_reference_off_when_the_preset_leaves_it_out() {
        let mut adapter = headphones_preset_adapter(true);

        let left = adapter
            .recall_preset("preset:1")
            .expect("the preset exists");
        assert!(left.is_empty(), "{left:?}");
        assert!(enabled(&adapter, HEADPHONES) && !enabled(&adapter, SPEAKERS));
        assert!(
            !enabled(&adapter, "builtin"),
            "the reference output is a member like any other"
        );
        assert!(
            adapter
                .snapshot()
                .speaker(&key("builtin"))
                .is_some_and(|speaker| speaker.is_reference()),
            "switched off, it stays the reference"
        );
    }

    // covers: S251, S252
    #[test]
    fn a_preset_saved_before_the_reference_was_a_member_leaves_it_alone_until_saved_again() {
        let mut adapter = headphones_preset_adapter(false);
        adapter.recall_preset("preset:1");
        assert!(enabled(&adapter, HEADPHONES) && !enabled(&adapter, SPEAKERS));
        assert!(
            enabled(&adapter, "builtin"),
            "the older preset leaves it alone"
        );
        assert!(
            !first_preset_marked(&adapter),
            "a settings save keeps it older"
        );

        let text = adapter.current_settings().to_json();
        let mut adapter = preset_adapter(Vec::new());
        adapter.restore(Settings::from_json(&text).unwrap().0);
        turn_on(&mut adapter, "builtin");
        adapter.recall_preset("preset:1");
        assert!(enabled(&adapter, "builtin"), "and so does the next launch");

        adapter.set_speaker_enabled(&key("builtin"), false);
        Backend::update_preset(&mut adapter, "preset:1").expect("updated");
        assert!(first_preset_marked(&adapter), "an update saves it again");
        turn_on(&mut adapter, "builtin");
        adapter.recall_preset("preset:1");
        assert!(!enabled(&adapter, "builtin"));
    }

    // covers: S252, S253
    #[test]
    fn an_older_preset_is_current_whether_the_reference_is_on_or_off() {
        let mut adapter = headphones_preset_adapter(false);
        adapter.recall_preset("preset:1");
        assert!(enabled(&adapter, "builtin"));
        assert_eq!(adapter.current_preset().as_deref(), Some("preset:1"));
        adapter.set_speaker_enabled(&key("builtin"), false);
        assert_eq!(adapter.current_preset().as_deref(), Some("preset:1"));
    }

    // covers: S251, S262
    #[test]
    fn a_save_with_only_the_reference_on_holds_the_reference() {
        let mut adapter = preset_adapter(Vec::new());
        Backend::save_preset(&mut adapter, "Built-in").expect("saved");
        let members: Vec<&str> = adapter.presets[0]
            .members
            .iter()
            .map(|member| member.key.as_str())
            .collect();
        assert_eq!(members, [key("builtin")]);
        assert!(first_preset_marked(&adapter));
    }

    // covers: S245, S252
    #[test]
    fn a_recall_skips_a_deleted_zone_even_after_a_new_zone_is_made() {
        let mut adapter = preset_adapter(Vec::new());
        turn_on(&mut adapter, HEADPHONES);
        adapter.new_zone_with(&key(HEADPHONES), "Kitchen");
        adapter.set_zone_volume("zone:2", 30.0);
        Backend::save_preset(&mut adapter, "Evening").expect("saved");
        adapter.delete_zone("zone:2");
        adapter.new_zone_with(&key(HEADPHONES), "Porch");
        adapter.recall_preset("preset:1");
        let zones = adapter.snapshot().zones;
        let porch = zones.iter().find(|zone| zone.name == "Porch").unwrap();
        assert_eq!(porch.volume, 100.0);
        assert_ne!(porch.id, "zone:2");
        let mut zones = adapter.presets[0].zones.iter();
        assert!(
            zones.all(|zone| zone.id != "zone:2"),
            "it leaves the preset"
        );
    }

    // covers: S251
    #[test]
    fn a_deleted_presets_id_is_never_given_to_a_new_preset() {
        let mut adapter = preset_adapter(Vec::new());
        turn_on(&mut adapter, HEADPHONES);
        Backend::save_preset(&mut adapter, "One").expect("saved");
        Backend::save_preset(&mut adapter, "Two").expect("saved");
        Backend::delete_preset(&mut adapter, "preset:2");
        Backend::save_preset(&mut adapter, "Three").expect("saved");
        assert_eq!(adapter.presets[1].id, "preset:3");
    }

    // covers: S245, S252
    #[test]
    fn an_older_files_preset_never_sets_a_new_zones_volume() {
        let mut evening = saved_preset(&[(key(SPEAKERS), None)]);
        evening.zones[0].id = "zone:2".to_owned();
        let mut adapter = preset_adapter(vec![evening]);
        turn_on(&mut adapter, HEADPHONES);
        adapter.new_zone_with(&key(HEADPHONES), "Porch");
        adapter.recall_preset("preset:1");
        let porch = adapter.snapshot().zones[1].clone();
        assert_eq!(porch.id, "zone:2", "the ID the file's preset stored at 45");
        assert_eq!((porch.name.as_str(), porch.volume), ("Porch", 100.0));
    }

    // covers: S245, S251
    #[test]
    fn a_settings_file_without_the_id_counters_gives_ids_above_every_stored_one() {
        let mut porch = zone(vec![key(SPEAKERS)]);
        porch.id = "zone:7".to_owned();
        let mut late = saved_preset(&[(key(SPEAKERS), None)]);
        late.id = "preset:5".to_owned();
        let old = Settings {
            speaker_zones: vec![zone(Vec::new()), porch],
            speaker_presets: vec![saved_preset(&[(key(SPEAKERS), None)]), late],
            ..Settings::default()
        };
        let mut json: serde_json::Value = serde_json::from_str(&old.to_json()).unwrap();
        let fields = json.as_object_mut().unwrap();
        fields.remove("last_zone_id");
        fields.remove("last_preset_id");
        let reopen = |text: &str| {
            let mut adapter = preset_adapter(Vec::new());
            adapter.restore(Settings::from_json(text).unwrap().0);
            turn_on(&mut adapter, HEADPHONES);
            adapter
        };
        let mut adapter = reopen(&json.to_string());
        adapter.new_zone_with(&key(HEADPHONES), "Den");
        Backend::save_preset(&mut adapter, "Night").expect("saved");
        assert_eq!(adapter.snapshot().zones[2].id, "zone:8");
        assert_eq!(adapter.presets[2].id, "preset:6");

        adapter.delete_zone("zone:8");
        Backend::delete_preset(&mut adapter, "preset:6");
        let mut adapter = reopen(&adapter.current_settings().to_json());
        adapter.new_zone_with(&key(HEADPHONES), "Den");
        Backend::save_preset(&mut adapter, "Night").expect("saved");
        assert_eq!(adapter.snapshot().zones[2].id, "zone:9");
        assert_eq!(adapter.presets[2].id, "preset:7");
    }

    // covers: S245, S251
    #[test]
    fn id_counters_at_their_largest_still_give_new_zones_and_presets_distinct_ids() {
        let edited = Settings {
            speaker_zones: vec![zone(vec![key(SPEAKERS)])],
            last_zone_id: u64::MAX,
            last_preset_id: u64::MAX,
            ..Settings::default()
        };
        let reopen = |text: &str| {
            let mut adapter = preset_adapter(Vec::new());
            adapter.restore(Settings::from_json(text).unwrap().0);
            turn_on(&mut adapter, HEADPHONES);
            adapter
        };
        let mut adapter = reopen(&edited.to_json());
        adapter.new_zone_with(&key(HEADPHONES), "Den");
        adapter.new_zone_with(&key(HEADPHONES), "Porch");
        Backend::save_preset(&mut adapter, "Night").expect("saved");
        Backend::save_preset(&mut adapter, "Late").expect("saved");

        let adapter = reopen(&adapter.current_settings().to_json());
        let zones: Vec<_> = adapter
            .snapshot()
            .zones
            .iter()
            .map(|zone| zone.name.clone())
            .collect();
        assert_eq!(zones, ["Downstairs", "Den", "Porch"]);
        let presets: Vec<_> = adapter
            .presets
            .iter()
            .map(|preset| preset.name.as_str())
            .collect();
        assert_eq!(presets, ["Night", "Late"]);
    }

    // covers: S251, S265
    #[test]
    fn a_hidden_speaker_is_never_saved_and_a_recall_names_it_hidden() {
        let mut adapter = preset_adapter(vec![saved_preset(&[
            (key(SPEAKERS), None),
            (key(HEADPHONES), None),
        ])]);
        adapter.hide_speaker(&key(HEADPHONES), "Headphones");
        adapter.recall_preset("preset:1");
        assert_eq!(
            preset_notices(&adapter),
            [left_off_notice(
                "Evening",
                &[("Headphones", PresetLeftOff::Hidden)]
            )]
        );
        assert!(!enabled(&adapter, HEADPHONES), "it stays hidden and off");

        Backend::save_preset(&mut adapter, "Night").expect("saved");
        let night = adapter.presets.last().expect("the new preset");
        assert!(
            night
                .members
                .iter()
                .all(|member| member.key != key(HEADPHONES)),
            "{night:?}"
        );
    }

    // covers: S265
    #[test]
    fn a_member_another_app_casts_to_stays_off_as_in_use() {
        let (mut adapter, fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_presets: vec![saved_preset(&[
                (key(SPEAKERS), None),
                (cc(CAST_KITCHEN), None),
            ])],
            ..Settings::default()
        });
        adapter.poll();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        fake.report(cast_ended(1, SessionEnd::TakenOver));
        adapter.poll();

        adapter.recall_preset("preset:1");
        assert_eq!(
            preset_notices(&adapter),
            [left_off_notice(
                "Evening",
                &[("Kitchen", PresetLeftOff::Busy)]
            )]
        );
    }

    // covers: S265
    #[test]
    fn a_member_its_stereo_pair_holds_stays_off_and_names_the_pair() {
        use crate::audio::airplay::tests::stereo_pair;

        let (mut adapter, fake, _) = airplay2_adapter(true);
        let (pair, left, right) = stereo_pair();
        fake.appear_in(&left, &pair);
        fake.appear_in(&right, &pair);
        fake.target(&pair);
        adapter.poll();
        adapter.restore(Settings {
            speaker_presets: vec![saved_preset(&[(key(SPEAKERS), None), (ap(&left), None)])],
            ..Settings::default()
        });
        adapter.poll();

        adapter.recall_preset("preset:1");
        assert_eq!(
            preset_notices(&adapter),
            [left_off_notice(
                "Evening",
                &[("Left", PresetLeftOff::InTarget("Living Room".to_owned()))]
            )]
        );
    }

    // covers: S228 (a pair's note names its members by their given names)
    #[test]
    fn a_stereo_pairs_note_names_its_members_by_their_given_names() {
        use crate::audio::airplay::tests::stereo_pair;

        let (mut adapter, fake, _) = airplay2_adapter(true);
        let (pair, left, right) = stereo_pair();
        fake.appear(&left);
        adapter.poll();
        adapter.rename_speaker(&ap(&left), "Window");
        fake.appear_in(&left, &pair);
        fake.appear_in(&right, &pair);
        fake.target(&pair);
        adapter.poll();
        let state = adapter.snapshot();
        let group = state
            .speaker("ap:pair:5f0c")
            .and_then(|row| row.group.clone())
            .expect("the pair's row");
        assert_eq!(group.members, ["Right", "Window"]);
    }

    // covers: S228
    #[test]
    fn a_member_its_renamed_stereo_pair_holds_names_the_pair_by_its_new_name() {
        use crate::audio::airplay::tests::stereo_pair;

        let (mut adapter, fake, _) = airplay2_adapter(true);
        let (pair, left, right) = stereo_pair();
        fake.appear(&left);
        adapter.poll();
        // Held by its pair it has no row, so its row is built here.
        let listed = adapter
            .audio
            .airplay_speakers()
            .into_iter()
            .find(|speaker| airplay_key(&speaker.id) == ap(&left))
            .expect("Left is listed until it names its pair");
        let left_id = listed.id.clone();
        fake.appear_in(&left, &pair);
        fake.appear_in(&right, &pair);
        fake.target(&pair);
        adapter.poll();
        adapter.rename_speaker("ap:pair:5f0c", "Lounge");
        let row = adapter.airplay_speaker(listed, None);
        assert_eq!(
            row.in_target.map(|target| target.name),
            Some("Lounge".to_owned())
        );

        adapter.switch_zone_member(&SpeakerKey::AirPlay(left_id), true);
        let notices = messages(&adapter);
        assert!(
            matches!(&notices[..], [NoticeMessage::AirPlayPlaysInGroup { target, .. }] if target == "Lounge"),
            "{notices:?}"
        );
    }

    // covers: S228
    #[test]
    fn a_member_names_a_stereo_pair_the_adapter_has_not_listed_yet_by_its_own_name() {
        use crate::audio::airplay::tests::stereo_pair;

        let (mut adapter, fake, _) = airplay2_adapter(true);
        let (pair, left, right) = stereo_pair();
        fake.appear(&left);
        adapter.poll();
        let listed = adapter
            .audio
            .airplay_speakers()
            .into_iter()
            .find(|speaker| airplay_key(&speaker.id) == ap(&left))
            .expect("Left is listed until it names its pair");
        fake.appear_in(&left, &pair);
        fake.appear_in(&right, &pair);
        fake.target(&pair);
        adapter.audio.poll();
        let row = adapter.airplay_speaker(listed, None);
        assert_eq!(
            row.in_target.map(|target| target.name),
            Some("Living Room".to_owned())
        );
    }

    // covers: S228
    #[test]
    fn the_member_password_notice_names_a_renamed_member_by_its_new_name() {
        use crate::audio::airplay::tests::stereo_pair;

        let (mut adapter, fake, _) = airplay2_adapter(true);
        let (pair, left, right) = stereo_pair();
        fake.appear(&right);
        adapter.poll();
        adapter.rename_speaker(&ap(&right), "Bedroom");
        fake.appear_in(&left, &pair);
        fake.appear_in(&right, &pair);
        fake.target(&pair);
        adapter.poll();
        adapter.set_speaker_enabled("ap:pair:5f0c", true);
        fake.fail(&right, ErrorKind::PasswordRequired);
        adapter.poll();
        adapter.submit_password(&ap(&right), "hunter2");
        fake.state(&left, AirPlayState::Playing);
        adapter.poll();

        fake.fail(&right, ErrorKind::WrongPassword);
        adapter.poll();
        let notices = messages(&adapter);
        assert!(
            matches!(&notices[..], [NoticeMessage::AirPlayMemberNeedsPassword { member, .. }] if member == "Bedroom"),
            "{notices:?}"
        );
    }

    // covers: P236
    #[test]
    fn an_unlisted_members_id_shows_without_hidden_characters() {
        let mut adapter = adapter();
        adapter.handle(BackendEvent::AirPlayMemberNeedsPassword {
            id: "pair:5f0c".into(),
            member_id: "raop:Den\n\u{202E}Fake".into(),
        });
        let notices = messages(&adapter);
        assert!(
            matches!(&notices[..], [NoticeMessage::AirPlayMemberNeedsPassword { member, .. }] if member == "raop:Den Fake"),
            "{notices:?}"
        );
    }

    // covers: P236
    #[test]
    fn an_unlisted_speakers_id_shows_without_hidden_characters() {
        let mut adapter = adapter();
        adapter.handle(BackendEvent::AirPlayTrouble {
            id: "raop:Den\n\u{202E}Fake".into(),
            problem: AirPlayProblem::TooManyAirPlay2Speakers,
        });
        let notices = messages(&adapter);
        assert!(
            matches!(&notices[..], [NoticeMessage::AirPlayRetrying { speaker, .. }] if speaker == "raop:Den Fake"),
            "{notices:?}"
        );
    }

    // covers: S223, P176
    #[test]
    fn a_stereo_pair_switched_on_stays_on_and_waits_while_its_member_password_prompt_is_open() {
        use crate::audio::airplay::tests::stereo_pair;

        let (mut adapter, fake, _) = airplay2_adapter(true);
        let (pair, left, right) = stereo_pair();
        fake.appear_in(&left, &pair);
        fake.appear_in(&right, &pair);
        fake.target(&pair);
        turn_on(&mut adapter, SPEAKERS);
        adapter.poll();
        let id = "ap:pair:5f0c";
        adapter.set_speaker_enabled(id, true);
        fake.fail(&right, ErrorKind::PasswordRequired);
        adapter.poll();
        assert!(adapter.snapshot().password_prompt.is_some());
        assert_eq!(
            format!("{:?}", state_of(&adapter, id)),
            "Waiting(ForPassword)"
        );
        adapter.cancel_password(&ap(&right));
        assert_eq!(format!("{:?}", state_of(&adapter, id)), "Off");

        // Right's listing asks for no password, so the pair joins first.
        adapter.set_speaker_enabled(id, true);
        fake.fail(&right, ErrorKind::PasswordRequired);
        adapter.poll();
        assert!(adapter.snapshot().password_prompt.is_some());
        assert_eq!(
            format!("{:?}", state_of(&adapter, id)),
            "Waiting(ForPassword)"
        );
        assert!(messages(&adapter).is_empty());
        fake.take_calls();
        adapter.submit_password(&ap(&right), "hunter2");
        assert!(
            matches!(&fake.take_calls()[..], [Call::AddTarget { id: added, .. }] if added == "pair:5f0c")
        );
        fake.state(&left, AirPlayState::Playing);
        adapter.poll();
        assert_eq!(format!("{:?}", state_of(&adapter, id)), "Playing");
        assert!(messages(&adapter).is_empty());
    }

    // covers: S223, P176
    #[test]
    fn a_stereo_pair_whose_member_refused_stays_off_until_turned_on_at_the_pc() {
        use crate::audio::airplay::tests::stereo_pair;

        let (mut adapter, fake, _) = airplay2_adapter(true);
        let (pair, left, right) = stereo_pair();
        let appear = || {
            fake.appear_in(&left, &pair);
            fake.appear_in(&right, &pair);
            fake.target(&pair);
        };
        appear();
        turn_on(&mut adapter, SPEAKERS);
        adapter.poll();
        let id = "ap:pair:5f0c";
        adapter.set_auto_connect(id, true);
        adapter.set_speaker_enabled_from_phone(id, true);
        assert!(speaker_of(&adapter, id).enabled);
        fake.fail(&right, ErrorKind::PasswordRequired);
        adapter.poll();
        assert!(!speaker_of(&adapter, id).enabled);
        fake.take_calls();

        adapter.set_speaker_enabled_from_phone(id, true);
        assert!(!speaker_of(&adapter, id).enabled, "for the phone");
        fake.target_gone(&pair);
        fake.gone(&left);
        fake.gone(&right);
        adapter.poll();
        appear();
        adapter.poll();
        assert!(!speaker_of(&adapter, id).enabled, "for auto-connect");
        let calls = fake.take_calls();
        assert!(
            !calls
                .iter()
                .any(|call| matches!(call, Call::AddTarget { .. })),
            "Left stays silent: {calls:?}"
        );

        adapter.set_speaker_enabled(id, true);
        assert!(speaker_of(&adapter, id).enabled, "the user's switch-on");
    }

    // covers: S223, P176
    #[test]
    fn a_stereo_pair_waiting_on_its_member_password_prompt_goes_off_with_one_notice_when_the_sender_stops()
     {
        use crate::audio::airplay::tests::stereo_pair;

        let (mut adapter, fake, _) = airplay2_adapter(true);
        let (pair, left, right) = stereo_pair();
        fake.appear_in(&left, &pair);
        fake.appear_in(&right, &pair);
        fake.target(&pair);
        turn_on(&mut adapter, SPEAKERS);
        adapter.poll();
        let id = "ap:pair:5f0c";
        adapter.set_speaker_enabled(id, true);
        fake.fail(&right, ErrorKind::PasswordRequired);
        adapter.poll();
        assert_eq!(
            format!("{:?}", state_of(&adapter, id)),
            "Waiting(ForPassword)"
        );

        fake.stop_running();
        adapter.poll();
        let state = adapter.snapshot();
        assert_eq!(state.password_prompt, None);
        assert!(!state.speaker(id).is_some_and(|row| row.enabled));
        assert_eq!(
            messages(&adapter),
            [
                NoticeMessage::AirPlayStopped,
                NoticeMessage::AirPlayCantPlay {
                    speaker: "Living Room".to_owned(),
                    problem: ui_model::AirPlayProblem::NeedsPassword,
                },
            ]
        );
    }

    // covers: S228
    #[test]
    fn the_airplay_ahead_notice_names_a_renamed_cast_speaker_by_its_new_name() {
        let (mut adapter, _airplay, kitchen, _) = airplay_adapter();
        let cast = FakeCast::default();
        cast.announce(CAST_LIVING, "Living Room", DEVICE_PORT);
        adapter.audio.set_cast(cast.link());
        adapter.poll();
        adapter.rename_speaker(&cc(CAST_LIVING), "Lounge");
        adapter.set_speaker_enabled(&ap(&kitchen), true);
        adapter.set_speaker_enabled(&cc(CAST_LIVING), true);
        adapter.audio.set_airplay_delay(&id_of(&kitchen), 3250.0);
        adapter.set_speaker_delay(&cc(CAST_LIVING), 20_000.0);
        adapter.poll();
        assert_eq!(
            messages(&adapter),
            [NoticeMessage::AirPlayAheadOfCast {
                speaker: "Lounge".to_owned(),
                tenths: 15,
            }]
        );
    }

    // covers: S228
    #[test]
    fn a_cast_groups_renamed_member_shows_its_new_name() {
        let (mut adapter, fake) = cast_adapter();
        fake.announce(CAST_ATTIC, "Attic", 32_123);
        adapter.poll();
        adapter.rename_speaker(&cc(CAST_KITCHEN), "Pantry");
        adapter.set_speaker_enabled(&cc(CAST_ATTIC), true);
        fake.report(HostEvent::Session {
            attempt: AttemptId(1),
            device: cast_device(CAST_ATTIC),
            event: SessionEvent::Members(vec![
                GroupMember {
                    device_id: CAST_KITCHEN.to_owned(),
                    id: Some(cast_device(CAST_KITCHEN)),
                    name: None,
                },
                GroupMember {
                    device_id: "garage".to_owned(),
                    id: None,
                    name: Some("Garage".to_owned()),
                },
            ]),
        });
        adapter.poll();
        let state = adapter.snapshot();
        let row = state.speaker(&cc(CAST_ATTIC)).expect("Attic is listed");
        assert_eq!(
            row.cast
                .as_ref()
                .and_then(|cast| cast.group.as_ref())
                .map(|group| &group.members),
            Some(&CastMembers::Known(vec![
                "Pantry".to_owned(),
                "Garage".to_owned()
            ]))
        );
    }

    // covers: S252
    #[test]
    fn a_recall_leaves_on_the_stereo_pair_that_holds_a_member() {
        use crate::audio::airplay::tests::stereo_pair;

        let (mut adapter, fake, _) = airplay2_adapter(true);
        let (pair, left, right) = stereo_pair();
        fake.appear_in(&left, &pair);
        fake.appear_in(&right, &pair);
        fake.target(&pair);
        adapter.poll();
        adapter.restore(Settings {
            speaker_presets: vec![saved_preset(&[(key(SPEAKERS), None), (ap(&left), None)])],
            ..Settings::default()
        });
        adapter.poll();
        adapter.set_speaker_enabled("ap:pair:5f0c", true);
        assert!(speaker_of(&adapter, "ap:pair:5f0c").enabled);

        adapter.recall_preset("preset:1");
        assert!(enabled(&adapter, SPEAKERS));
        assert!(
            speaker_of(&adapter, "ap:pair:5f0c").enabled,
            "Left plays through it"
        );
    }

    // covers: S252
    #[test]
    fn a_recall_switches_off_an_unplugged_output_that_is_on() {
        let mut adapter = preset_adapter(vec![saved_preset(&[(key(SPEAKERS), None)])]);
        turn_on(&mut adapter, HEADPHONES);
        adapter.audio_mut().disconnect_output(HEADPHONES);
        adapter.poll();
        adapter.recall_preset("preset:1");
        adapter.audio_mut().connect_output(HEADPHONES, "Headphones");
        adapter.poll();
        assert!(!enabled(&adapter, HEADPHONES), "it comes back off");
        assert_eq!(adapter.current_preset().as_deref(), Some("preset:1"));
    }

    /// While the sender's AirPlay 2 path is off, a stereo pair needs AirPlay 2
    /// (as on the Mac).
    // covers: S265
    #[test]
    fn a_stereo_pair_needs_airplay2_while_the_path_is_off() {
        use crate::audio::airplay::tests::stereo_pair;

        let (mut adapter, fake, _) = airplay2_adapter(false);
        let (pair, left, right) = stereo_pair();
        fake.appear_in(&left, &pair);
        fake.appear_in(&right, &pair);
        fake.target(&pair);
        adapter.poll();
        adapter.restore(Settings {
            speaker_presets: vec![saved_preset(&[
                (key(SPEAKERS), None),
                ("ap:pair:5f0c".to_owned(), None),
            ])],
            ..Settings::default()
        });
        adapter.poll();
        let reasons = |adapter: &AudioAdapter<MockBackend>| -> Vec<PresetLeftOff> {
            preset_notices(adapter)
                .into_iter()
                .flat_map(|notice| match notice {
                    NoticeMessage::PresetLeftOff { left_off, .. } => {
                        left_off.into_iter().map(|(_, reason)| reason).collect()
                    }
                    _ => Vec::new(),
                })
                .collect()
        };

        adapter.recall_preset("preset:1");
        assert_eq!(reasons(&adapter), [PresetLeftOff::NeedsAirPlay2]);
    }

    /// The zone side of the test above: the click plan sees the pair needing
    /// AirPlay 2.
    // covers: S265
    #[test]
    fn a_zone_stereo_pair_needs_airplay2_while_the_path_is_off() {
        use crate::audio::airplay::tests::stereo_pair;

        let (mut adapter, fake, _) = airplay2_adapter(false);
        let (pair, left, right) = stereo_pair();
        fake.appear_in(&left, &pair);
        fake.appear_in(&right, &pair);
        fake.target(&pair);
        adapter.poll();
        adapter.add_zone("Lounge", &[ap(&left), "ap:pair:5f0c".to_owned()]);
        let id = "zone:1";
        let check = |adapter: &AudioAdapter<MockBackend>| {
            let state = adapter.snapshot();
            let zone = adapter.zones.get(id).expect("the zone").clone();
            let facts = adapter.zone_member_facts(&state, &zone, &[]);
            let (_, _, pair_member) = facts
                .iter()
                .find(|(key, _, _)| key.to_string() == "ap:pair:5f0c")
                .expect("the pair is a member");
            assert!(pair_member.needs_airplay2);
        };
        check(&adapter);
    }

    /// `AUDIOSYNC_AIRPLAY2` turns the sender's AirPlay 2 path on, so a pair it
    /// can't find is not found, not short of AirPlay 2.
    // covers: S265
    #[test]
    fn with_the_airplay2_variable_set_a_stereo_pair_does_not_need_airplay2() {
        let (mut adapter, _, _) = airplay2_adapter(false);
        adapter.airplay2_switch_env = Some("1".to_owned());
        adapter.restore(Settings {
            speaker_presets: vec![saved_preset(&[
                (key(SPEAKERS), None),
                ("ap:pair:5f0c".to_owned(), None),
            ])],
            ..Settings::default()
        });
        adapter.poll();

        adapter.recall_preset("preset:1");
        assert_eq!(
            preset_notices(&adapter),
            [left_off_notice("Evening", &[("", PresetLeftOff::NotFound)])]
        );
    }

    /// A member its pair holds has no row of its own, yet it is there.
    // covers: S247
    #[test]
    fn a_zone_member_its_pair_holds_plays_as_part_of_it_and_can_be_swapped() {
        use crate::audio::airplay::tests::stereo_pair;

        let (mut adapter, fake, _) = airplay2_adapter(true);
        let (pair, left, right) = stereo_pair();
        fake.appear_in(&left, &pair);
        fake.appear_in(&right, &pair);
        fake.target(&pair);
        adapter.poll();
        adapter.add_zone("Lounge", &[ap(&left), key(HEADPHONES)]);
        let state = adapter.snapshot();
        let zone = &state.zones[0];
        let pair_name = speaker_of(&adapter, "ap:pair:5f0c").name;
        assert_eq!(
            state.zone_note(zone, ui_model::ZoneRow::NotFound(&ap(&left))),
            Some(ui_model::ZoneNote::InTarget(&pair_name))
        );

        adapter.use_target_instead(&ap(&left));
        assert_eq!(
            adapter.snapshot().zones[0].members,
            ["ap:pair:5f0c".to_owned(), key(HEADPHONES)]
        );
    }

    /// As on the Mac, the pair takes the place of its first member here and
    /// leaves the zone it was in.
    // covers: S247
    #[test]
    fn use_target_instead_moves_the_pair_here_and_drops_its_other_members() {
        use crate::audio::airplay::tests::stereo_pair;

        let (mut adapter, fake, _) = airplay2_adapter(true);
        let (pair, left, right) = stereo_pair();
        fake.appear_in(&left, &pair);
        fake.appear_in(&right, &pair);
        fake.target(&pair);
        adapter.poll();
        adapter.add_zone("Porch", &["ap:pair:5f0c".to_owned()]);
        adapter.add_zone("Lounge", &[key(HEADPHONES), ap(&left), ap(&right)]);
        adapter.use_target_instead(&ap(&right));
        let zones = adapter.snapshot().zones;
        assert!(zones[0].members.is_empty(), "{:?}", zones[0].members);
        assert_eq!(
            zones[1].members,
            [key(HEADPHONES), "ap:pair:5f0c".to_owned()]
        );
    }

    /// A hidden member of the pair leaves the zone too, so showing it again
    /// does not put it beside its pair.
    // covers: S247
    #[test]
    fn use_target_instead_drops_a_hidden_member_of_the_pair() {
        use crate::audio::airplay::tests::stereo_pair;

        let (mut adapter, fake, _) = airplay2_adapter(true);
        let (pair, left, right) = stereo_pair();
        fake.appear(&right);
        adapter.poll();
        adapter.add_zone("Lounge", &[ap(&left), ap(&right)]);
        adapter.hide_speaker(&ap(&right), "AirPlay");
        fake.appear_in(&left, &pair);
        fake.appear_in(&right, &pair);
        fake.target(&pair);
        adapter.poll();
        adapter.use_target_instead(&ap(&left));
        assert_eq!(
            adapter.snapshot().zones[0].members,
            ["ap:pair:5f0c".to_owned()]
        );
    }

    /// As on the Mac, a stereo pair a zone holds while AirPlay 2 is off says
    /// it needs AirPlay 2, not that it isn't found.
    // covers: S246
    #[test]
    fn a_zone_stereo_pair_the_sender_cant_list_says_it_needs_airplay2() {
        use crate::audio::airplay::tests::stereo_pair;

        let (mut adapter, fake, _) = airplay2_adapter(false);
        let (pair, left, right) = stereo_pair();
        fake.appear_in(&left, &pair);
        fake.appear_in(&right, &pair);
        fake.target(&pair);
        adapter.poll();
        adapter.add_zone("Lounge", &["ap:pair:5f0c".to_owned(), key(HEADPHONES)]);
        let state = adapter.snapshot();
        let zone = &state.zones[0];
        let notes: Vec<_> = state
            .zone_rows(zone)
            .into_iter()
            .map(|row| state.zone_note(zone, row))
            .collect();
        assert_eq!(
            notes,
            [
                Some(ui_model::ZoneNote::NeedsAirPlay2),
                Some(ui_model::ZoneNote::NotFound)
            ]
        );
    }

    /// As on the Mac, the Cast note reads the Cast speaker that is on, not
    /// the listed rows: one switched on before a browse found it still
    /// refuses the zone's Cast member, so the member keeps its note.
    // covers: S246
    #[test]
    fn a_cast_member_kept_off_by_an_unlisted_cast_speaker_keeps_its_note() {
        let (mut adapter, fake) = cast_adapter();
        adapter.add_zone("Lounge", &[key(SPEAKERS), cc(CAST_LIVING)]);
        adapter.set_speaker_enabled(&key(SPEAKERS), true);
        fake.withdraw(CAST_KITCHEN, "Kitchen");
        adapter.poll();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        adapter.set_running(false);
        adapter.poll();
        let state = adapter.snapshot();
        assert!(!state.running);
        assert!(state.speaker(&cc(CAST_KITCHEN)).is_none());
        let zone = state.zones[0].clone();
        adapter.toggle_zone(&zone.id);
        let state = adapter.snapshot();
        let living = state
            .speaker(&cc(CAST_LIVING))
            .expect("Living Room is listed");
        assert!(
            !living.enabled,
            "Kitchen is still on, so Living Room is refused"
        );
        assert_eq!(
            state.zone_note(&zone, ui_model::ZoneRow::Listed(living)),
            Some(ui_model::ZoneNote::CastStayedOff)
        );
    }

    // covers: S265, S266
    #[test]
    fn a_member_that_fails_to_start_after_a_recall_goes_into_the_preset_notice() {
        let (mut adapter, fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_presets: vec![saved_preset(&[
                (key(SPEAKERS), None),
                (cc(CAST_KITCHEN), None),
            ])],
            ..Settings::default()
        });
        adapter.poll();
        adapter.recall_preset("preset:1");
        assert!(messages(&adapter).is_empty(), "{:?}", messages(&adapter));

        fake.report(cast_ended(
            1,
            SessionEnd::Failed(CastSessionError::Connect(ConnectError::NoAddress)),
        ));
        adapter.poll();
        assert_eq!(
            messages(&adapter),
            [left_off_notice(
                "Evening",
                &[("Kitchen", PresetLeftOff::CantPlay)]
            )],
            "one notice, and no Cast notice of its own"
        );

        // Switched on by the user, it is no longer the recall's: the preset
        // notice goes, and a new failure has its own notice.
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        adapter.poll();
        assert!(preset_notices(&adapter).is_empty());
        fake.report(cast_ended(
            2,
            SessionEnd::Failed(CastSessionError::Connect(ConnectError::NoAddress)),
        ));
        adapter.poll();
        assert!(
            messages(&adapter).contains(&cast_cant_play("Kitchen", UiCastProblem::NotResponding))
        );
    }

    // covers: C131
    #[test]
    fn the_unauthenticated_warning_stays_once_the_speaker_plays() {
        let (mut adapter, _fake) = cast_adapter();
        adapter.poll();
        adapter.handle(BackendEvent::CastUnauthenticated {
            id: CAST_KITCHEN.to_owned(),
        });
        adapter.handle(BackendEvent::CastPlaying {
            id: CAST_KITCHEN.to_owned(),
        });
        assert!(
            messages(&adapter).contains(&cast_cant_play("Kitchen", UiCastProblem::Unauthenticated)),
            "{:?}",
            messages(&adapter)
        );
    }

    // covers: C131
    #[test]
    fn the_unauthenticated_warning_ends_when_its_speaker_is_switched_off_any_way() {
        type SwitchOff = fn(&mut AudioAdapter<MockBackend>);
        let ways: [(&str, SwitchOff); 3] = [
            ("its switch", |adapter| {
                adapter.set_speaker_enabled(&cc(CAST_KITCHEN), false);
            }),
            ("its zone", |adapter| adapter.toggle_zone("zone:1")),
            ("a preset", |adapter| {
                adapter.recall_preset("preset:1");
            }),
        ];
        for (way, switch_off) in ways {
            let (mut adapter, _fake) = cast_adapter();
            adapter.restore(Settings {
                speaker_zones: vec![zone(vec![cc(CAST_KITCHEN)])],
                speaker_presets: vec![saved_preset(&[(key(SPEAKERS), None)])],
                ..Settings::default()
            });
            adapter.poll();
            turn_on(&mut adapter, SPEAKERS);
            adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
            adapter.handle(BackendEvent::CastUnauthenticated {
                id: CAST_KITCHEN.to_owned(),
            });
            let warned = cast_cant_play("Kitchen", UiCastProblem::Unauthenticated);
            assert_eq!(messages(&adapter), [warned], "{way}: warned");
            switch_off(&mut adapter);
            let state = adapter.snapshot();
            assert!(!state.speaker(&cc(CAST_KITCHEN)).unwrap().enabled, "{way}");
            assert!(
                messages(&adapter).is_empty(),
                "{way}: {:?}",
                messages(&adapter)
            );
        }
    }

    // covers: S246, S252, S266, C43
    #[test]
    fn a_takeover_after_a_recall_keeps_its_notice_so_the_next_recall_sees_it_busy() {
        let (mut adapter, fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_presets: vec![saved_preset(&[
                (key(SPEAKERS), None),
                (cc(CAST_KITCHEN), None),
            ])],
            ..Settings::default()
        });
        adapter.poll();
        adapter.recall_preset("preset:1");
        fake.report(cast_ended(1, SessionEnd::TakenOver));
        adapter.poll();
        assert!(
            messages(&adapter).contains(&cast_cant_play("Kitchen", UiCastProblem::TakenOver)),
            "{:?}",
            messages(&adapter)
        );
        assert!(preset_notices(&adapter).is_empty());

        adapter.recall_preset("preset:1");
        assert_eq!(
            preset_notices(&adapter),
            [left_off_notice(
                "Evening",
                &[("Kitchen", PresetLeftOff::Busy)]
            )]
        );
    }

    /// As on the Mac, a takeover outlives its notice: a zone click leaves
    /// the speaker off until the user switches it on.
    // covers: S246, C2
    #[test]
    fn a_zone_click_leaves_a_taken_over_cast_member_off_after_its_notice_goes() {
        let (mut adapter, fake) = cast_adapter();
        adapter.add_zone("Lounge", &[key(SPEAKERS), cc(CAST_KITCHEN)]);
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        fake.report(cast_ended(1, SessionEnd::TakenOver));
        adapter.poll();
        Backend::dismiss_all_notices(&mut adapter);

        adapter.toggle_zone("zone:1");
        assert!(enabled(&adapter, SPEAKERS));
        assert!(!speaker_of(&adapter, &cc(CAST_KITCHEN)).enabled);

        adapter.toggle_zone("zone:1");
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), false);
        adapter.toggle_zone("zone:1");
        assert!(speaker_of(&adapter, &cc(CAST_KITCHEN)).enabled);
    }

    /// As on the Mac, a switch-on refused as busy keeps the takeover mark.
    // covers: S246, C2
    #[test]
    fn a_busy_refusal_keeps_a_cast_member_taken_over_for_the_next_zone_click() {
        let (mut adapter, fake) = cast_adapter();
        adapter.add_zone("Lounge", &[key(SPEAKERS), cc(CAST_KITCHEN)]);
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        fake.report(cast_ended(1, SessionEnd::TakenOver));
        adapter.poll();
        adapter.set_speaker_enabled(&cc(CAST_LIVING), true);
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        assert!(messages(&adapter).contains(&cast_cant_play("Kitchen", UiCastProblem::Busy)));
        adapter.set_speaker_enabled(&cc(CAST_LIVING), false);
        Backend::dismiss_all_notices(&mut adapter);

        adapter.toggle_zone("zone:1");
        assert!(enabled(&adapter, SPEAKERS));
        assert!(!speaker_of(&adapter, &cc(CAST_KITCHEN)).enabled);
    }

    /// The zone row reads the takeover as the click does: with Speakers on
    /// it shows on, and a click switches it off.
    // covers: S246, C2
    #[test]
    fn a_zone_shows_on_while_its_taken_over_cast_member_is_off_after_the_notice_goes() {
        let (mut adapter, fake) = cast_adapter();
        adapter.add_zone("Lounge", &[key(SPEAKERS), cc(CAST_KITCHEN)]);
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        fake.report(cast_ended(1, SessionEnd::TakenOver));
        adapter.poll();
        adapter.set_speaker_enabled(&key(SPEAKERS), true);
        Backend::dismiss_all_notices(&mut adapter);

        let state = adapter.snapshot();
        assert_ne!(state.zone_state(&state.zones[0]), SpeakerState::Off);
        adapter.toggle_zone("zone:1");
        assert!(!enabled(&adapter, SPEAKERS));
    }

    /// As on the Mac, a recall after the takeover notice is dismissed still
    /// leaves the speaker off as in use.
    // covers: S246, S265, C2
    #[test]
    fn a_recall_leaves_a_taken_over_cast_member_off_after_its_notice_goes() {
        let (mut adapter, fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_presets: vec![saved_preset(&[
                (key(SPEAKERS), None),
                (cc(CAST_KITCHEN), None),
            ])],
            ..Settings::default()
        });
        adapter.poll();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        fake.report(cast_ended(1, SessionEnd::TakenOver));
        adapter.poll();
        let notice = adapter
            .notices
            .iter()
            .find(|(subject, _)| **subject == NoticeSubject::Cast(CAST_KITCHEN.to_owned()))
            .map(|(_, posted)| posted.id)
            .expect("the takeover notice");
        Backend::dismiss_notice(&mut adapter, notice);

        adapter.recall_preset("preset:1");
        assert!(!speaker_of(&adapter, &cc(CAST_KITCHEN)).enabled);
        assert_eq!(
            preset_notices(&adapter),
            [left_off_notice(
                "Evening",
                &[("Kitchen", PresetLeftOff::Busy)]
            )]
        );
    }

    // covers: S266
    #[test]
    fn a_recall_from_the_app_opens_the_password_or_pin_prompt_of_a_speaker_it_switches_on() {
        let (mut adapter, _fake, _, study) = airplay_adapter();
        adapter.restore(Settings {
            speaker_presets: vec![saved_preset(&[(key(SPEAKERS), None), (ap(&study), None)])],
            ..Settings::default()
        });
        adapter.poll();
        adapter.recall_preset("preset:1");
        assert_eq!(
            adapter.snapshot().password_prompt,
            Some(PasswordPrompt {
                speaker_id: ap(&study),
                name: "Study".to_owned(),
                wrong: false,
            })
        );

        let (mut adapter, fake, loft) = airplay2_adapter(true);
        adapter.restore(Settings {
            speaker_presets: vec![saved_preset(&[(key(SPEAKERS), None), (ap(&loft), None)])],
            ..Settings::default()
        });
        adapter.poll();
        fake.take_calls();
        adapter.recall_preset("preset:1");
        assert!(starts_a_pairing(&fake.take_calls()));
        fake.pairing(&loft, PairingEvent::PinRequested);
        adapter.poll();
        assert_eq!(
            adapter.snapshot().pin_prompt.map(|prompt| prompt.phase),
            Some(PinPhase::Ready)
        );
    }

    // covers: S266
    #[test]
    fn a_member_that_was_on_before_a_recall_keeps_its_own_failure_notice() {
        let (mut adapter, fake) = cast_adapter();
        adapter.restore(Settings {
            speaker_presets: vec![saved_preset(&[
                (key(SPEAKERS), None),
                (cc(CAST_KITCHEN), None),
            ])],
            ..Settings::default()
        });
        adapter.poll();
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        adapter.poll();
        assert!(adapter.snapshot().running);

        adapter.recall_preset("preset:1");
        fake.report(cast_ended(
            1,
            SessionEnd::Failed(CastSessionError::Connect(ConnectError::NoAddress)),
        ));
        adapter.poll();
        assert!(
            messages(&adapter).contains(&cast_cant_play("Kitchen", UiCastProblem::NotResponding)),
            "{:?}",
            messages(&adapter)
        );
        assert!(preset_notices(&adapter).is_empty());
    }

    // covers: S251
    #[test]
    fn save_as_preset_stops_at_the_most_presets_a_settings_file_keeps() {
        let full: Vec<SavedPreset> = (1..=crate::settings::MAX_ENTRIES)
            .map(|n| {
                let mut preset = saved_preset(&[(key(SPEAKERS), None)]);
                preset.id = format!("preset:{n}");
                preset
            })
            .collect();
        let mut adapter = preset_adapter(full);
        turn_on(&mut adapter, SPEAKERS);
        assert_eq!(adapter.presets.len(), ui_model::MAX_PRESETS);
        assert_eq!(
            Backend::save_preset(&mut adapter, "One more"),
            Err(PresetError::Full)
        );
        assert_eq!(adapter.presets.len(), ui_model::MAX_PRESETS);

        Backend::delete_preset(&mut adapter, "preset:3");
        Backend::save_preset(&mut adapter, "One more").expect("room again");
    }

    // covers: S228
    #[test]
    fn a_renamed_cast_speaker_shows_and_is_named_by_its_new_name() {
        let (mut adapter, _fake) = cast_adapter();
        adapter.rename_speaker(&cc(CAST_LIVING), "Den");
        let row = speaker_of(&adapter, &cc(CAST_LIVING));
        assert_eq!(row.name, "Den");
        assert_eq!(row.system_name, "Living Room");
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        adapter.set_speaker_enabled(&cc(CAST_LIVING), true);
        assert!(messages(&adapter).contains(&cast_cant_play("Den", UiCastProblem::Busy)));
        adapter.rename_speaker(&cc(CAST_LIVING), " ");
        assert_eq!(speaker_of(&adapter, &cc(CAST_LIVING)).name, "Living Room");
    }

    // covers: S394
    #[test]
    fn quitting_keeps_a_cast_offset_set_since_the_last_poll() {
        let (mut adapter, fake) = cast_adapter();
        let file = test_dir("cast-memory-quit").join("cast-speakers.json");
        adapter.set_cast_file(Some(file.clone()), false);
        adapter.save_settings();
        assert!(!file.exists(), "nothing changed, nothing is written");

        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 250.0);
        adapter.save_settings();
        let saved = std::fs::read_to_string(&file).expect("the file is written");
        assert_eq!(DeviceMemory::from_json(&saved), fake.state().memory);
        assert_eq!(
            DeviceMemory::from_json(&saved).offset(&cast_device(CAST_KITCHEN)),
            Some(std::time::Duration::from_millis(250))
        );
    }

    // covers: S385, S394
    #[test]
    fn a_slow_save_of_the_cast_file_stops_no_poll_and_a_quit_saves_the_last_offset() {
        let (mut adapter, fake) = cast_adapter();
        let file = test_dir("cast-memory-slow-disk").join("cast-speakers.json");
        adapter.set_cast_file(Some(file.clone()), false);
        adapter.wait_for_saves_as_the_app();
        let offset = |bytes: &[u8]| {
            let memory = DeviceMemory::from_json(&String::from_utf8_lossy(bytes));
            let offset = memory.offset(&cast_device(CAST_KITCHEN));
            offset.map(|offset| offset.as_millis())
        };
        let on_disk = || offset(&std::fs::read(&file).unwrap_or_default());
        let disk = hold(&file);
        for delay in [100.0, 200.0, 250.0] {
            adapter.set_speaker_delay(&cc(CAST_KITCHEN), delay);
            adapter.poll();
        }
        assert!(disk.is_busy(), "no poll waited for the disk");
        disk.let_go();
        poll_until(&mut adapter, |_| on_disk() == Some(250));
        let written: Vec<_> = disk.writes().iter().map(|bytes| offset(bytes)).collect();
        assert_eq!(
            written,
            [Some(100), Some(250)],
            "in order, and the last state wins"
        );

        // One that fails as the app quits is tried once more, with the offset set since.
        let disk = hold(&file);
        disk.fail_once();
        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 300.0);
        adapter.poll();
        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 350.0);
        disk.let_go();
        adapter.save_settings();
        adapter.shut_down();
        assert_eq!(on_disk(), Some(350));
        let saved = std::fs::read_to_string(&file).expect("the file is written");
        assert_eq!(DeviceMemory::from_json(&saved), fake.state().memory);
    }

    // covers: S385
    #[test]
    fn a_cast_speakers_file_that_didnt_read_is_kept_aside_once_before_it_is_saved_over() {
        let (mut adapter, _fake) = cast_adapter();
        let folder = test_dir("cast-memory-ignored");
        let file = folder.join("cast-speakers.json");
        std::fs::write(&file, b"{ not json").expect("written");
        adapter.set_cast_file(Some(file.clone()), false);
        adapter.poll();
        adapter.save_settings();
        let kept = || crate::data_folder::copies_kept_aside(&folder, "cast-speakers.ignored");
        assert!(kept().is_empty(), "opening it keeps nothing aside");
        assert_eq!(std::fs::read(&file).expect("the file"), b"{ not json");

        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 250.0);
        adapter.save_settings();
        assert_eq!(kept(), [b"{ not json".to_vec()]);
        let saved = std::fs::read_to_string(&file).expect("the file is written");
        assert_eq!(
            DeviceMemory::from_json(&saved).offset(&cast_device(CAST_KITCHEN)),
            Some(std::time::Duration::from_millis(250))
        );

        std::fs::write(&file, b"not json either").expect("written");
        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 300.0);
        adapter.save_settings();
        assert_eq!(kept().len(), 1, "one copy a run");
    }

    // covers: S170 (a line names no folder of the user's profile)
    #[test]
    fn the_log_names_a_cast_speakers_file_kept_aside_without_its_folder() {
        let (mut adapter, _fake) = cast_adapter();
        let folder = test_dir("cast-memory-kept-aside-log");
        let file = folder.join("cast-speakers.json");
        std::fs::write(&file, b"{ not json").expect("written");
        let log = folder.join(FILE_NAME);
        adapter.log = DebugLog::new(Some(log.clone()));
        adapter.set_cast_file(Some(file), false);

        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 250.0);
        adapter.save_settings();
        assert!(adapter.log.flush(TEST_FLUSH));
        let messages = read_messages(&log);
        let line = messages
            .iter()
            .find(|message| message.contains("kept aside"))
            .expect("the copy is logged");
        assert!(line.contains("cast-speakers.ignored-"), "{line}");
        assert!(!line.contains("cast-memory-kept-aside-log"), "{line}");
    }

    // covers: S385
    #[test]
    fn a_cast_speakers_file_unread_at_launch_keeps_its_entries_when_it_reads_by_the_first_save() {
        let (mut adapter, _fake) = cast_adapter();
        let folder = test_dir("cast-memory-unread-at-launch");
        let file = folder.join("cast-speakers.json");
        let earlier = format!(
            r#"{{"{}":{{"format":"flac","offsetMs":120}},"{}":{{"offsetMs":90}}}}"#,
            cast_device(CAST_LIVING),
            cast_device(CAST_KITCHEN)
        );
        std::fs::write(&file, &earlier).expect("written");
        // Locked at launch, it reads again by the first save.
        adapter.set_cast_file(Some(file.clone()), true);
        adapter.poll();
        adapter.save_settings();
        let kept = || crate::data_folder::copies_kept_aside(&folder, "cast-speakers.ignored");
        assert!(kept().is_empty(), "opening it keeps nothing aside");
        assert_eq!(std::fs::read_to_string(&file).expect("the file"), earlier);

        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 250.0);
        adapter.save_settings();
        assert_eq!(kept(), [earlier.into_bytes()]);
        let ms = std::time::Duration::from_millis;
        let saved = DeviceMemory::from_json(&std::fs::read_to_string(&file).expect("written"));
        assert_eq!(saved.offset(&cast_device(CAST_KITCHEN)), Some(ms(250)));
        assert_eq!(saved.offset(&cast_device(CAST_LIVING)), Some(ms(120)));
        assert_eq!(
            saved.format(&cast_device(CAST_LIVING)),
            audiosync_cast::audio::Codec::Flac
        );

        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 300.0);
        adapter.save_settings();
        let saved = DeviceMemory::from_json(&std::fs::read_to_string(&file).expect("written"));
        assert_eq!(saved.offset(&cast_device(CAST_LIVING)), Some(ms(120)));
        assert_eq!(kept().len(), 1, "one copy a run");
    }

    // covers: S385 (0 set before the late read wins over the file's offset)
    #[test]
    fn an_offset_set_to_zero_before_an_unread_cast_file_reads_wins_over_the_file() {
        let (mut adapter, _fake) = cast_adapter();
        let folder = test_dir("cast-memory-zero-before-late-read");
        let file = folder.join("cast-speakers.json");
        let earlier = format!(r#"{{"{}":{{"offsetMs":200}}}}"#, cast_device(CAST_KITCHEN));
        std::fs::write(&file, &earlier).expect("written");
        adapter.set_cast_file(Some(file.clone()), true);
        adapter.poll();

        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 0.0);
        adapter.save_settings();
        let saved = DeviceMemory::from_json(&std::fs::read_to_string(&file).expect("written"));
        assert_eq!(
            saved.offset(&cast_device(CAST_KITCHEN)).unwrap_or_default(),
            std::time::Duration::ZERO
        );
    }

    // covers: S385
    #[test]
    fn a_cast_speakers_file_with_a_stray_byte_the_launch_reads_isnt_kept_aside() {
        let (mut adapter, _fake) = cast_adapter();
        let folder = test_dir("cast-memory-stray-byte");
        let file = folder.join("cast-speakers.json");
        let mut bytes =
            format!(r#"{{"{}":{{"offsetMs":120,"x":""#, cast_device(CAST_LIVING)).into_bytes();
        bytes.extend_from_slice(&[0xff, b'"', b'}', b'}']);
        assert!(DeviceMemory::read_json(&String::from_utf8_lossy(&bytes)).is_some());
        std::fs::write(&file, &bytes).expect("written");
        adapter.set_cast_file(Some(file.clone()), false);

        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 250.0);
        adapter.save_settings();
        let kept = crate::data_folder::copies_kept_aside(&folder, "cast-speakers.ignored");
        assert!(kept.is_empty(), "{} copies kept", kept.len());
    }

    /// A Cast adapter launched over the settings in `dir`, with the Cast
    /// speakers file there too.
    fn cast_adapter_saving_to(dir: &std::path::Path) -> (AudioAdapter<MockBackend>, FakeCast) {
        let mut audio = launch_audio();
        let fake = FakeCast::default();
        fake.announce(CAST_KITCHEN, "Kitchen", DEVICE_PORT);
        audio.set_cast(fake.link());
        let mut adapter = launch(audio, &dir.join(settings::FILE_NAME));
        adapter.set_cast_file(Some(dir.join("cast-speakers.json")), false);
        adapter.poll();
        (adapter, fake)
    }

    // covers: S394
    #[test]
    fn a_cast_speakers_file_written_again_clears_the_not_saved_notice_the_settings_dont_hold() {
        let dir = test_dir("cast-memory-unsaved");
        let (mut adapter, _fake) = cast_adapter_saving_to(&dir);
        let cast_blocked = crate::data_folder::temporary_path(&dir.join("cast-speakers.json"));
        std::fs::create_dir(&cast_blocked).expect("blocked");
        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 250.0);
        adapter.poll();
        assert_eq!(messages(&adapter), [NoticeMessage::SettingsNotSaved]);
        std::fs::remove_dir(&cast_blocked).expect("unblocked");
        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 300.0);
        adapter.poll();
        assert!(messages(&adapter).is_empty());

        // A settings file that still can't be saved keeps its notice.
        let blocked = crate::data_folder::temporary_path(&dir.join(settings::FILE_NAME));
        std::fs::create_dir(&blocked).expect("blocked");
        adapter.set_master_volume(64.0);
        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 350.0);
        adapter.poll();
        assert_eq!(messages(&adapter), [NoticeMessage::SettingsNotSaved]);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S394
    #[test]
    fn a_settings_save_that_works_keeps_the_notice_while_the_cast_file_cant_be_written() {
        let dir = test_dir("cast-memory-unsaved-settings-saved");
        let (mut adapter, _fake) = cast_adapter_saving_to(&dir);
        let cast_blocked = crate::data_folder::temporary_path(&dir.join("cast-speakers.json"));
        std::fs::create_dir(&cast_blocked).expect("blocked");
        let path = dir.join(settings::FILE_NAME);
        let blocked = crate::data_folder::temporary_path(&path);
        std::fs::create_dir(&blocked).expect("blocked");
        adapter.set_master_volume(64.0);
        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 250.0);
        adapter.poll();
        assert_eq!(messages(&adapter), [NoticeMessage::SettingsNotSaved]);
        std::fs::remove_dir(&blocked).expect("unblocked");
        adapter.set_master_volume(65.0);
        adapter.poll();
        assert_eq!(SettingsFile::at(path).load().0.master_volume, 65.0);
        assert_eq!(messages(&adapter), [NoticeMessage::SettingsNotSaved]);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S394
    #[test]
    fn a_cast_offset_set_back_to_the_one_in_its_file_clears_the_not_saved_notice() {
        let dir = test_dir("cast-memory-unsaved-set-back");
        let (mut adapter, _fake) = cast_adapter_saving_to(&dir);
        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 100.0);
        adapter.poll();
        let blocked = crate::data_folder::temporary_path(&dir.join("cast-speakers.json"));
        std::fs::create_dir(&blocked).expect("blocked");
        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 250.0);
        adapter.poll();
        assert_eq!(messages(&adapter), [NoticeMessage::SettingsNotSaved]);
        std::fs::remove_dir(&blocked).expect("unblocked");
        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 100.0);
        adapter.poll();
        assert!(messages(&adapter).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S394
    #[test]
    fn the_last_save_tells_a_cast_offset_is_unsaved_when_its_file_cant_be_written() {
        let dir = test_dir("cast-memory-last-save");
        let (mut adapter, _fake) = cast_adapter_saving_to(&dir);
        let blocked = crate::data_folder::temporary_path(&dir.join("cast-speakers.json"));
        std::fs::create_dir(&blocked).expect("blocked");
        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 250.0);
        assert!(!adapter.save_settings(), "the Cast file is still blocked");
        std::fs::remove_dir(&blocked).expect("unblocked");
        assert!(adapter.save_settings());
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: C2
    #[test]
    fn a_refused_cast_speakers_notice_stays_while_the_other_starts_playing() {
        let (mut adapter, fake) = cast_adapter();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        adapter.set_speaker_enabled(&cc(CAST_LIVING), true);
        fake.report(HostEvent::Session {
            attempt: AttemptId(1),
            device: cast_device(CAST_KITCHEN),
            event: SessionEvent::Playing,
        });
        adapter.poll();
        assert_eq!(
            adapter
                .snapshot()
                .speaker(&cc(CAST_KITCHEN))
                .unwrap()
                .cast
                .as_ref()
                .unwrap()
                .state,
            CastState::Playing
        );
        assert_eq!(
            messages(&adapter),
            [cast_cant_play("Living Room", UiCastProblem::Busy)]
        );
    }

    // covers: C80
    #[test]
    fn a_cast_session_that_ends_badly_turns_its_speaker_off_with_a_notice() {
        let (mut adapter, fake) = cast_adapter();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        fake.report(cast_ended(
            1,
            SessionEnd::Failed(CastSessionError::Connect(ConnectError::NoAddress)),
        ));
        adapter.poll();
        assert!(
            messages(&adapter).contains(&cast_cant_play("Kitchen", UiCastProblem::NotResponding))
        );
        let state = adapter.snapshot();
        assert!(!state.speaker(&cc(CAST_KITCHEN)).unwrap().enabled);
        assert!(!state.running);

        // Turned on again, the notice goes.
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        assert!(messages(&adapter).is_empty());
    }

    // covers: S162
    #[test]
    fn streaming_stops_when_the_only_cast_speaker_on_ends_its_session() {
        let (mut adapter, fake) = cast_adapter();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        assert!(adapter.snapshot().running);
        fake.report(cast_ended(1, SessionEnd::Stopped));
        adapter.poll();
        let state = adapter.snapshot();
        assert!(!state.speaker(&cc(CAST_KITCHEN)).unwrap().enabled);
        assert!(!state.running);
    }

    // covers: S162
    #[test]
    fn a_cast_speaker_that_leaves_the_list_while_reconnecting_keeps_streaming() {
        let (mut adapter, fake) = cast_adapter();
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        fake.report(HostEvent::Session {
            attempt: AttemptId(1),
            device: cast_device(CAST_KITCHEN),
            event: SessionEvent::Playing,
        });
        adapter.poll();
        fake.withdraw(CAST_KITCHEN, "Kitchen");
        fake.report(HostEvent::Session {
            attempt: AttemptId(1),
            device: cast_device(CAST_KITCHEN),
            event: SessionEvent::Recovering(audiosync_cast::error::EndReason::Silent),
        });
        adapter.poll();
        let state = adapter.snapshot();
        assert!(state.running);
        assert!(state.speaker(&cc(CAST_KITCHEN)).unwrap().enabled);
    }

    // covers: S394
    #[test]
    fn a_late_end_of_an_older_cast_attempt_changes_nothing() {
        let (mut adapter, fake) = cast_adapter();
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), false);
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        assert_eq!(fake.state().started.len(), 2);
        fake.report(cast_ended(1, SessionEnd::TakenOver));
        adapter.poll();
        assert!(messages(&adapter).is_empty());
        assert!(
            adapter
                .snapshot()
                .speaker(&cc(CAST_KITCHEN))
                .unwrap()
                .enabled
        );
    }

    // covers: C77
    #[test]
    fn a_cast_delay_is_its_offset_that_local_outputs_wait_for_and_is_saved() {
        let (mut adapter, fake) = cast_adapter();
        let file = test_dir("cast-memory").join("cast-speakers.json");
        adapter.set_cast_file(Some(file.clone()), false);
        turn_on(&mut adapter, SPEAKERS);
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), true);
        adapter.set_speaker_delay(&cc(CAST_KITCHEN), 400.0);
        assert_eq!(
            fake.state().memory.offset(&cast_device(CAST_KITCHEN)),
            Some(std::time::Duration::from_millis(400))
        );
        assert_eq!(
            adapter
                .snapshot()
                .speaker(&cc(CAST_KITCHEN))
                .unwrap()
                .delay_ms,
            Some(400.0)
        );
        assert_eq!(local_delay(&adapter, SPEAKERS), 19_200, "400 ms");
        adapter.poll();
        let saved = std::fs::read_to_string(&file).expect("the file is written");
        assert_eq!(DeviceMemory::from_json(&saved), fake.state().memory);

        adapter.set_speaker_delay(&cc(CAST_KITCHEN), -300.0);
        assert_eq!(
            adapter
                .snapshot()
                .speaker(&cc(CAST_KITCHEN))
                .unwrap()
                .delay_ms,
            Some(0.0),
            "an offset only holds the others back"
        );
        adapter.set_speaker_enabled(&cc(CAST_KITCHEN), false);
        assert_eq!(local_delay(&adapter, SPEAKERS), 0);
    }
}
