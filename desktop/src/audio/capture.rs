//! What process loopback captures, which sources to offer, the formats a
//! capture asks Windows for, and the conversion of captured packets into the
//! shared ring, through the equalizer, and into the AirPlay sender. An input
//! device is captured from its own capture endpoint instead, through the same
//! formats and conversion.
//!
//! Process loopback captures the render streams of a process tree: either
//! only that tree (one app), or everything except it (the whole system,
//! without AudioSync). AudioSync must never capture its own output, or the
//! delayed copies would be captured again and echo (spec S10). So the whole
//! system excludes AudioSync's own tree, and an app is refused when its tree
//! contains AudioSync, or AudioSync's tree contains it. Both are decided on
//! process creation times where they can be read (see [`super::process`]),
//! so an app that only got the ID of an exited process in AudioSync's
//! ancestry can be captured. Where they can't be read, or AudioSync is
//! missing from the snapshot, AudioSync refuses rather than capture itself.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use audiosync_core::channels::{InputPair, fold_to_stereo, pair_to_stereo};
use audiosync_core::clock;
use audiosync_core::eq::EqProcessor;
use audiosync_core::resample::Resampler;
use audiosync_core::ring::{RingWriter, is_supported_rate};

use super::SESSION_RATE;
use super::airplay::FeedLease;
use super::backend::{BackendError, SourceId, SourceInfo};
use super::calibration::{CalibrationTap, Route};
use super::cast::CastLease;
use super::outputs::{EndpointReading, is_hands_free};
use super::process::{IDLE_PID, ProcessTable, SYSTEM_PID};
use super::routing::EndpointAudio;
use crate::adapter::compare_app_names;

/// The name of the whole-system source in English, as the macOS app shows
/// it: for logs and the mock. The UI, and AirPlay receivers while no track
/// counts, show its own, translated label.
pub const WHOLE_SYSTEM_NAME: &str = "All System Audio";

/// Which render streams a process loopback capture includes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopbackMode {
    /// Only the target process and its descendants
    /// (`PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE`).
    IncludeTree,
    /// Every process except the target and its descendants
    /// (`PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE`).
    ExcludeTree,
}

/// How to activate a process loopback capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Activation {
    /// Include or exclude the target's tree.
    pub mode: LoopbackMode,
    /// The process whose tree is included or excluded.
    pub target_pid: u32,
}

/// What a capture opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureTarget {
    /// A process loopback capture.
    Loopback(Activation),
    /// Process loopback captures of several apps, each including one tree,
    /// mixed into one stream; the set can change while it runs, and may be
    /// empty (silence in real time).
    Mix(Vec<Activation>),
    /// The capture endpoint of an input device, by endpoint ID.
    Input {
        /// The endpoint ID.
        endpoint_id: String,
        /// The channel pair it plays ([`InputPair::index`]); 0 is channels
        /// 1-2, captured as Windows mixes the device to stereo, as before
        /// pairs could be chosen.
        pair: u16,
    },
}

/// The capture for `source`: an input device's own endpoint, playing the
/// channel pair `input_pairs` keeps for it, or the process loopback capture
/// [`decide_activation`] decides on. Several apps are decided from their top
/// processes only; [`decide_apps_capture`] adds the instances that have an
/// audio session.
pub fn decide_capture(
    source: &SourceId,
    own_pid: u32,
    processes: &ProcessTable,
    input_pairs: &BTreeMap<String, u16>,
) -> Result<CaptureTarget, BackendError> {
    match source {
        SourceId::Input { endpoint_id } => Ok(CaptureTarget::Input {
            endpoint_id: endpoint_id.clone(),
            pair: input_pairs.get(endpoint_id).copied().unwrap_or(0),
        }),
        SourceId::Apps { root_pids, .. } => decide_mix(root_pids, own_pid, processes),
        _ => decide_activation(source, own_pid, processes).map(CaptureTarget::Loopback),
    }
}

/// The most loopbacks one mix reads: one capture thread waits on them all,
/// and Windows waits on at most 64 handles, one of them the stop event.
pub const MAX_MIX_APPS: usize = 63;

/// The loopbacks for several apps: each tree [`decide_activation`] accepts,
/// once, the first [`MAX_MIX_APPS`]. A tree it refuses (one that quit, or
/// holds or is held by AudioSync) is skipped, so AudioSync never captures
/// itself; only none left fails, with the first tree's error.
fn decide_mix(
    root_pids: &[u32],
    own_pid: u32,
    processes: &ProcessTable,
) -> Result<CaptureTarget, BackendError> {
    let accepted = mix_trees(root_pids, own_pid, processes);
    if accepted.is_empty() {
        let first_error = root_pids.iter().find_map(|&root_pid| {
            decide_activation(&SourceId::App { root_pid }, own_pid, processes).err()
        });
        return Err(first_error.unwrap_or(BackendError::SourceGone));
    }
    Ok(CaptureTarget::Mix(accepted))
}

/// The trees of `root_pids` that [`decide_activation`] accepts, each once,
/// at most [`MAX_MIX_APPS`].
fn mix_trees(root_pids: &[u32], own_pid: u32, processes: &ProcessTable) -> Vec<Activation> {
    let mut accepted: Vec<Activation> = Vec::new();
    for &root_pid in root_pids {
        if let Ok(activation) = decide_activation(&SourceId::App { root_pid }, own_pid, processes)
            && !accepted.contains(&activation)
            && accepted.len() < MAX_MIX_APPS
        {
            accepted.push(activation);
        }
    }
    accepted
}

/// The capture for an "only these" mix as it plays: its top processes
/// `root_pids` that still run one of `executables`, and every app with an
/// audio session running one of them (an instance started later, or a
/// second one). Fails as [`decide_capture`] does when none of them runs.
pub fn decide_apps_capture(
    processes: &ProcessTable,
    session_pids: &[u32],
    own_pid: u32,
    root_pids: &[u32],
    executables: &[String],
) -> Result<CaptureTarget, BackendError> {
    let chosen = |executable: &str| {
        executables
            .iter()
            .any(|name| name.eq_ignore_ascii_case(executable))
    };
    // A process ID a chosen app held may have gone to another app since.
    let mut roots: Vec<u32> = root_pids
        .iter()
        .copied()
        .filter(|&pid| {
            processes
                .get(pid)
                .is_some_and(|entry| chosen(&entry.executable))
        })
        .collect();
    roots.extend(session_apps(processes, session_pids, own_pid, chosen));
    decide_mix(&roots, own_pid, processes)
}

/// The capture for an "all except" source: the loopbacks of
/// [`apps_except`], mixed. With no other app to capture it is a mix of
/// none, which writes silence until one joins.
pub fn decide_except_capture(
    processes: &ProcessTable,
    session_pids: &[u32],
    own_pid: u32,
    excluded: &[String],
) -> CaptureTarget {
    let roots = apps_except(processes, session_pids, own_pid, excluded);
    CaptureTarget::Mix(mix_trees(&roots, own_pid, processes))
}

/// The apps an "all except" source mixes: one top process per app owning one
/// of the audio sessions `session_pids`, as [`source_list`] offers them,
/// except those running one of `excluded` (executable file names, compared
/// without case). Windows' loopback can leave out only one process tree, so
/// "all except" captures each other app with an audio session instead.
pub fn apps_except(
    processes: &ProcessTable,
    session_pids: &[u32],
    own_pid: u32,
    excluded: &[String],
) -> Vec<u32> {
    session_apps(processes, session_pids, own_pid, |executable| {
        !excluded
            .iter()
            .any(|name| name.eq_ignore_ascii_case(executable))
    })
}

/// The top processes of the apps [`source_list`] offers whose executable
/// `keep` accepts.
fn session_apps(
    processes: &ProcessTable,
    session_pids: &[u32],
    own_pid: u32,
    keep: impl Fn(&str) -> bool,
) -> Vec<u32> {
    source_list(processes, session_pids, None, own_pid)
        .into_iter()
        .filter_map(|source| match source.id {
            SourceId::App { root_pid } if keep(&source.executable) => Some(root_pid),
            _ => None,
        })
        .collect()
}

/// The process loopback capture for `source`, with AudioSync running as
/// `own_pid` and the running processes in `processes`. An input device has
/// none ([`BackendError::NotAnApp`]): [`decide_capture`] opens its endpoint.
///
/// The whole system excludes AudioSync's own tree. An app includes the tree
/// of its top process, unless that process is not an app, no longer runs,
/// is AudioSync or one of its descendants, or may be an ancestor of AudioSync
/// (which happens when the user picks the app that started AudioSync, such
/// as Explorer or a terminal). An app that got the ID of a process in
/// AudioSync's ancestry after that process exited is no ancestor when the
/// creation times show it started after the process that names that ID as
/// its parent. When they can't show it, it counts as one, and every app does
/// while AudioSync is missing from `processes`.
pub fn decide_activation(
    source: &SourceId,
    own_pid: u32,
    processes: &ProcessTable,
) -> Result<Activation, BackendError> {
    let root_pid = match source {
        SourceId::WholeSystem => {
            return Ok(Activation {
                mode: LoopbackMode::ExcludeTree,
                target_pid: own_pid,
            });
        }
        SourceId::App { root_pid } => *root_pid,
        // Several apps take several loopbacks: `decide_capture` decides each.
        SourceId::Apps { .. } | SourceId::AppsExcept { .. } | SourceId::Input { .. } => {
            return Err(BackendError::NotAnApp);
        }
    };
    if root_pid == IDLE_PID || root_pid == SYSTEM_PID {
        return Err(BackendError::NotAnApp);
    }
    if root_pid == own_pid {
        return Err(BackendError::OwnProcess);
    }
    if !processes.contains(root_pid) {
        return Err(BackendError::SourceGone);
    }
    // A process created before AudioSync is never one AudioSync started,
    // whatever ID it names as its parent. Capturing its tree can't capture
    // AudioSync unless AudioSync is in that tree, which the next check
    // decides.
    if processes.in_tree(root_pid, own_pid) {
        return Err(BackendError::OwnProcess);
    }
    // AudioSync's ancestors: the walk up its recorded parent IDs stops where
    // a process created after the child holds the ID, and goes on where a
    // creation time is unknown. Without AudioSync's own entry, nothing is
    // ruled out.
    if !processes.contains(own_pid) || processes.in_tree(own_pid, root_pid) {
        return Err(BackendError::ContainsAudioSync);
    }
    Ok(Activation {
        mode: LoopbackMode::IncludeTree,
        target_pid: root_pid,
    })
}

/// How the whole system is captured besides process loopback (S480).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemRoute {
    /// The render endpoint captured by endpoint loopback.
    pub endpoint: String,
    /// The processes playing on other endpoints, each captured with its
    /// tree by process loopback, in the order found.
    pub apps: Vec<u32>,
    /// While an app left out for a call plays on the endpoint, the other
    /// processes playing there, each heard from its own process loopback
    /// instead of the endpoint's; all others while AudioSync's copy still
    /// plays on the default output beside such an app; `None` otherwise.
    pub players: Option<Vec<u32>>,
}

impl SystemRoute {
    /// With `moving` heard beside its `players`, those whose trees are apart from
    /// every one taken and from `others`, as far as they fit one mix (S480).
    pub fn keeping(mut self, moving: &[u32], others: &[u32], processes: &ProcessTable) -> Self {
        for &pid in moving {
            let Some(players) = &mut self.players else {
                break;
            };
            let mut taken = self.apps.iter().chain(&*players).chain(others);
            let apart = |&other| !processes.in_tree(other, pid) && !processes.in_tree(pid, other);
            if taken.all(apart) && self.apps.len() + players.len() + 2 < MAX_MIX_APPS {
                players.push(pid);
            }
        }
        self
    }
}

/// The route of the whole system (S480): endpoint loopback of the default
/// render endpoint, or of `named` (an endpoint's ID or name) when given,
/// whatever plays where and at any volume, which the capture undoes; and
/// process loopback of each process that plays on another endpoint, but
/// those of `left_out` (a call's, S486) and relays of another endpoint's
/// sound. While one of `left_out` but a relay plays on that endpoint, the other
/// processes there are taken by process loopback too, when their trees are
/// apart from every other one taken, from AudioSync's and from `left_out`'s.
/// While one of `local_outputs` (AudioSync's own copies) is on it and an app is
/// left out, every process is heard on its own, and the caller leaves that
/// endpoint unheard. `None`, process loopback without AudioSync's tree, when that endpoint
/// isn't listed, such a copy is on it with no app left out, a tree captured on its
/// own also plays there or holds AudioSync, or the trees would not fit one mix.
pub fn system_route(
    audio: &[EndpointAudio],
    own_pid: u32,
    processes: &ProcessTable,
    local_outputs: &[String],
    named: Option<&str>,
    left_out: &[u32],
) -> Option<SystemRoute> {
    let relays = relays(audio, processes);
    let players = |endpoint: &EndpointAudio| {
        let mut pids = players_on(endpoint, own_pid, processes);
        pids.retain(|pid| !relays.contains(pid));
        pids
    };
    let endpoint = audio.iter().find(|endpoint| endpoint.is_captured(named))?;
    let apart = |heard: &[u32], pid: u32| {
        let others = heard.iter().chain(left_out).chain([&own_pid]);
        others
            .filter(|&&other| other != pid)
            .all(|&other| !processes.in_tree(other, pid) && !processes.in_tree(pid, other))
    };
    if local_outputs.contains(&endpoint.id) {
        let mut heard: Vec<u32> = audio.iter().flat_map(&players).collect();
        heard.retain(|pid| !left_out.contains(pid));
        heard.sort_unstable();
        heard.dedup();
        let fits = heard.len() + 2 <= MAX_MIX_APPS
            && processes.contains(own_pid)
            && heard.iter().all(|&pid| apart(&heard, pid));
        // Process loopback alone would carry the call.
        let call = left_out.iter().any(|pid| !relays.contains(pid));
        return (call && fits).then(|| SystemRoute {
            endpoint: endpoint.id.clone(),
            apps: Vec::new(),
            players: Some(heard),
        });
    }
    let there = players(endpoint);
    let mut apps: Vec<u32> = Vec::new();
    for other in audio.iter().filter(|other| other.id != endpoint.id) {
        for pid in players(other) {
            if apps.contains(&pid) || left_out.contains(&pid) {
                continue;
            }
            if !processes.contains(own_pid)
                || processes.in_tree(own_pid, pid)
                || there.iter().any(|&played| processes.in_tree(played, pid))
            {
                return None;
            }
            apps.push(pid);
        }
    }
    let call_there = endpoint
        .active_pids
        .iter()
        .any(|pid| left_out.contains(pid) && !relays.contains(pid));
    let players: Vec<u32> = there
        .iter()
        .copied()
        .filter(|pid| !left_out.contains(pid))
        .collect();
    let heard: Vec<u32> = apps.iter().chain(&players).copied().collect();
    let apart = players.iter().all(|&player| apart(&heard, player));
    let players = (call_there && apart && heard.len() + 2 <= MAX_MIX_APPS).then_some(players);
    (apps.len() + 2 <= MAX_MIX_APPS).then(|| SystemRoute {
        endpoint: endpoint.id.clone(),
        apps,
        players,
    })
}

/// The processes that look like a recorder of one endpoint passing its sound
/// on to another, as an equalizer on a virtual cable does: active on two
/// endpoints or more, at the whole mix of one where another tree sounds too
/// while sounding on another, or silent on all. What they record is captured
/// already (S480).
pub(super) fn relays(audio: &[EndpointAudio], processes: &ProcessTable) -> Vec<u32> {
    let mut pids: Vec<u32> = audio
        .iter()
        .flat_map(|endpoint| endpoint.active_pids.iter().copied())
        .collect();
    pids.sort_unstable();
    pids.dedup();
    pids.retain(|&pid| {
        let on: Vec<&EndpointAudio> = audio
            .iter()
            .filter(|endpoint| endpoint.active_pids.contains(&pid))
            .collect();
        let sounding = |endpoint: &EndpointAudio| !endpoint.silent_pids.contains(&pid);
        on.len() >= 2
            && (!on.iter().any(|endpoint| sounding(endpoint))
                || on.iter().any(|recorded| {
                    recorded.mix_pids.contains(&pid)
                        && recorded.active_pids.iter().any(|&other| {
                            !processes.in_tree(other, pid) && !recorded.silent_pids.contains(&other)
                        })
                        && on
                            .iter()
                            .any(|other| other.id != recorded.id && sounding(other))
                }))
    });
    pids
}

/// The processes outside AudioSync's tree with an active session on
/// `endpoint`. Recorders count too: no level tells one from an app that
/// plays alone, and capturing a recorder adds only silence.
fn players_on(endpoint: &EndpointAudio, own_pid: u32, processes: &ProcessTable) -> Vec<u32> {
    endpoint
        .active_pids
        .iter()
        .copied()
        .filter(|&pid| !processes.in_tree(pid, own_pid))
        .collect()
}

/// The endpoints of `audio` a process outside AudioSync's tree has an active
/// session on (S480).
pub fn playing_endpoints<'a>(
    audio: &'a [EndpointAudio],
    own_pid: u32,
    processes: &'a ProcessTable,
) -> impl Iterator<Item = &'a EndpointAudio> {
    audio
        .iter()
        .filter(move |endpoint| !players_on(endpoint, own_pid, processes).is_empty())
}

/// The name to show for an executable: its file name without `.exe`, with a
/// capital first letter (`spotify.exe` becomes `Spotify`).
pub fn display_name(executable: &str) -> String {
    let stem = match executable.len().checked_sub(4) {
        Some(cut)
            if executable.is_char_boundary(cut)
                && executable[cut..].eq_ignore_ascii_case(".exe") =>
        {
            &executable[..cut]
        }
        _ => executable,
    };
    let mut chars = stem.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => executable.to_owned(),
    }
}

/// Executables whose windows belong to the system shell, to another app they
/// host, or to a vendor's background helper, so their windows never make them
/// an app to offer.
const WINDOW_HOSTS: [&str; 10] = [
    "ApplicationFrameHost.exe",
    "PickerHost.exe",
    "TextInputHost.exe",
    "msedgewebview2.exe",
    "SystemSettings.exe",
    "ShellExperienceHost.exe",
    "StartMenuExperienceHost.exe",
    "RazerAppEngine.exe",
    "explorer.exe",
    "Taskmgr.exe",
];

/// The app a taskbar window of process `pid` stands for: its app's top
/// process, or the app that started it when it is that app's helper (named
/// after it, as Steam's `steamwebhelper.exe`) or an embedded web view.
fn window_app(processes: &ProcessTable, pid: u32) -> u32 {
    let root = processes.app_root(pid);
    let stem = |pid: u32| {
        processes.get(pid).map(|entry| {
            let name = entry.executable.to_lowercase();
            name.strip_suffix(".exe").unwrap_or(&name).to_owned()
        })
    };
    match (processes.parent(root), stem(root)) {
        (Some(parent), Some(own)) if processes.contains(parent) => {
            let parent_stem = stem(parent).unwrap_or_default();
            if own == "msedgewebview2" || (!parent_stem.is_empty() && own.starts_with(&parent_stem))
            {
                processes.app_root(parent)
            } else {
                root
            }
        }
        _ => root,
    }
}

/// The sources to offer: the whole system, then one entry per app that owns
/// one of the audio sessions `session_pids`, and one per executable among
/// the other apps that show a window (`window_pids`), by name. When the
/// windows are known, only apps with a taskbar window ([`window_app`]) are
/// offered, as the Mac offers only regular apps; `None` offers every app
/// with a session.
///
/// Each session's process leads to its app's top process
/// ([`ProcessTable::app_root`]), so an app with several audio processes is
/// listed once. Processes that no longer run, and apps that
/// [`decide_activation`] would refuse (AudioSync's own tree and its
/// ancestors), are left out.
pub fn source_list(
    processes: &ProcessTable,
    session_pids: &[u32],
    window_pids: Option<&[u32]>,
    own_pid: u32,
) -> Vec<SourceInfo> {
    let regular: Option<Vec<u32>> = window_pids.map(|pids| {
        pids.iter()
            .filter(|&&pid| processes.contains(pid))
            .map(|&pid| window_app(processes, pid))
            .filter(|&root| {
                processes.get(root).is_some_and(|entry| {
                    !WINDOW_HOSTS
                        .iter()
                        .any(|host| host.eq_ignore_ascii_case(&entry.executable))
                })
            })
            .collect()
    });
    let own_executable = processes
        .get(own_pid)
        .map(|entry| entry.executable.as_str())
        .unwrap_or_default();
    let mut apps: Vec<SourceInfo> = Vec::new();
    let windowed = regular.iter().flatten().map(|&pid| (pid, false));
    for (pid, has_session) in session_pids.iter().map(|&pid| (pid, true)).chain(windowed) {
        if !processes.contains(pid) {
            continue;
        }
        let root_pid = processes.app_root(pid);
        let source = SourceId::App { root_pid };
        if regular
            .as_ref()
            .is_some_and(|roots| !roots.contains(&root_pid))
            || apps.iter().any(|app| app.id == source)
            || decide_activation(&source, own_pid, processes).is_err()
        {
            continue;
        }
        let executable = processes
            .get(root_pid)
            .map(|entry| entry.executable.clone())
            .unwrap_or_default();
        // As the Mac never offers its own bundle ID, another copy of
        // AudioSync isn't offered either.
        if executable.eq_ignore_ascii_case(own_executable)
            || !has_session
                && apps
                    .iter()
                    .any(|app| app.executable.eq_ignore_ascii_case(&executable))
        {
            continue;
        }
        apps.push(SourceInfo {
            id: source,
            name: display_name(&executable),
            executable,
            channels: 0,
            hands_free: false,
        });
    }
    sort_by_name(&mut apps);
    let mut sources = Vec::with_capacity(apps.len() + 1);
    sources.push(SourceInfo {
        id: SourceId::WholeSystem,
        name: WHOLE_SYSTEM_NAME.to_owned(),
        executable: String::new(),
        channels: 0,
        hands_free: false,
    });
    sources.extend(apps);
    sources
}

fn sort_by_name(apps: &mut [SourceInfo]) {
    apps.sort_by(|a, b| {
        compare_app_names(&a.name, &b.name).then_with(|| a.executable.cmp(&b.executable))
    });
}

/// Reads the name the app whose top process has this ID gives itself.
pub type NameReader = Arc<dyn Fn(u32) -> Option<String> + Send + Sync>;

/// The names apps give themselves, by executable compared without case.
#[derive(Default)]
pub struct AppNames {
    known: Arc<Mutex<HashMap<String, Option<String>>>>,
    reading: Option<JoinHandle<()>>,
}

impl AppNames {
    /// Starts reading with `read`, on a thread of its own, the names of the
    /// apps among `sources` whose executable was never asked for: one read
    /// can take most of a second, and the window lists sources every few
    /// seconds.
    pub fn ask(&mut self, sources: &[SourceInfo], read: &NameReader) {
        let unseen: Vec<(u32, String)> = {
            let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            sources
                .iter()
                .filter_map(|source| match source.id {
                    SourceId::App { root_pid } => {
                        let key = source.executable.to_lowercase();
                        (!known.contains_key(&key)).then(|| {
                            known.insert(key.clone(), None);
                            (root_pid, key)
                        })
                    }
                    _ => None,
                })
                .collect()
        };
        if unseen.is_empty() {
            return;
        }
        let known = Arc::clone(&self.known);
        let read = Arc::clone(read);
        let earlier = self.reading.take();
        self.reading = Some(thread::spawn(move || {
            if let Some(earlier) = earlier {
                let _ = earlier.join();
            }
            for (pid, key) in unseen {
                let name = read(pid);
                known
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(key, name);
            }
        }));
    }

    /// The name read for `executable`, compared without case, once it
    /// arrived and isn't blank.
    pub fn name(&self, executable: &str) -> Option<String> {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        let name = known.get(&executable.to_lowercase())?.as_deref()?.trim();
        (!name.is_empty()).then(|| name.to_owned())
    }

    /// The name to show for `executable`: the one read, else its own.
    pub fn label(&self, executable: &str) -> String {
        self.name(executable)
            .unwrap_or_else(|| display_name(executable))
    }

    #[cfg(test)]
    pub fn wait(&mut self) {
        if let Some(reading) = self.reading.take() {
            let _ = reading.join();
        }
    }
}

/// Names each app among `sources` (a [`source_list`]) by the name it gives
/// itself as far as `names` read it, as the Mac shows an app's own name, and
/// sorts the apps again.
pub fn name_apps(sources: &mut [SourceInfo], names: &AppNames) {
    for source in sources.iter_mut() {
        if matches!(source.id, SourceId::App { .. })
            && let Some(name) = names.name(&source.executable)
        {
            source.name = name;
        }
    }
    let first_app = usize::from(
        sources
            .first()
            .is_some_and(|source| source.id == SourceId::WholeSystem),
    );
    sort_by_name(&mut sources[first_app..]);
}

/// The input devices to offer, from the active capture endpoints Windows
/// listed, by name, then endpoint ID. An endpoint without an ID can't be
/// opened. A Bluetooth hands-free one ([`is_hands_free`]) is marked: opening
/// it switches the headset to call mode, which interrupts its stereo sound.
/// One without a readable name shows its ID. VB-CABLE's "CABLE Output" is
/// left out: it carries the silent output's sound (VC45).
pub fn input_sources(readings: Vec<EndpointReading>) -> Vec<SourceInfo> {
    let mut inputs: Vec<SourceInfo> = readings
        .into_iter()
        .filter_map(|reading| {
            let endpoint_id = reading.id.ok()?;
            let properties = reading.properties.unwrap_or_default();
            if properties.vb_cable {
                return None;
            }
            let name = properties
                .name
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| endpoint_id.clone());
            Some(SourceInfo {
                id: SourceId::Input { endpoint_id },
                name,
                executable: String::new(),
                channels: properties.channels.unwrap_or(0),
                hands_free: is_hands_free(properties.enumerator.as_deref().unwrap_or_default()),
            })
        })
        .collect();
    inputs.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id_text().cmp(b.id_text()))
    });
    inputs
}

impl SourceInfo {
    /// The endpoint ID of an input device, empty for other sources.
    fn id_text(&self) -> &str {
        match &self.id {
            SourceId::Input { endpoint_id } => endpoint_id,
            _ => "",
        }
    }
}

/// The app that runs `executable` now, found among all running processes,
/// so it is found whether or not it has an audio session: the app of process
/// `root_pid` while that process still runs `executable`, else the app of
/// the first other process that does. `None` when no process runs it, so a
/// process ID that another program got after the app quit never counts.
///
/// Whether the app may be captured is left to [`decide_activation`].
pub fn running_app(
    processes: &ProcessTable,
    root_pid: u32,
    executable: &str,
) -> Option<SourceInfo> {
    let pid = processes
        .running(executable)
        .find(|&pid| pid == root_pid)
        .or_else(|| processes.running(executable).next())?;
    let root_pid = processes.app_root(pid);
    let executable = processes.get(root_pid)?.executable.clone();
    Some(SourceInfo {
        id: SourceId::App { root_pid },
        name: display_name(&executable),
        executable,
        channels: 0,
        hands_free: false,
    })
}

/// A sample type a capture can deliver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleType {
    /// 32-bit IEEE float.
    F32,
    /// 16-bit signed integer PCM.
    I16,
}

/// An interleaved PCM stream format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamFormat {
    /// The sample type.
    pub sample: SampleType,
    /// Frames per second.
    pub rate: u32,
    /// Channels per frame.
    pub channels: u16,
}

impl StreamFormat {
    /// Bits per sample.
    pub fn bits(&self) -> u16 {
        match self.sample {
            SampleType::F32 => 32,
            SampleType::I16 => 16,
        }
    }

    /// Bytes per frame (`nBlockAlign`).
    pub fn block_align(&self) -> usize {
        usize::from(self.channels) * usize::from(self.bits() / 8)
    }
}

/// One way to initialize a process loopback capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureAttempt {
    /// The format asked for. Process loopback has no mix format of its own,
    /// so the capture always names one.
    pub format: StreamFormat,
    /// Whether to let Windows convert to that format
    /// (`AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM`).
    pub autoconvert: bool,
    /// The channels that play as L and R.
    pub pair: InputPair,
}

/// The ways a capture is initialized, tried in order until Windows accepts
/// one: stereo float at the session rate first, which needs no conversion
/// here, then 16-bit at the session rate, then 16-bit at 44.1 kHz, which
/// [`CaptureConverter`] converts.
pub const CAPTURE_ATTEMPTS: [CaptureAttempt; 4] = [
    CaptureAttempt {
        format: StreamFormat {
            sample: SampleType::F32,
            rate: SESSION_RATE,
            channels: 2,
        },
        autoconvert: true,
        pair: InputPair::FIRST,
    },
    CaptureAttempt {
        format: StreamFormat {
            sample: SampleType::F32,
            rate: SESSION_RATE,
            channels: 2,
        },
        autoconvert: false,
        pair: InputPair::FIRST,
    },
    CaptureAttempt {
        format: StreamFormat {
            sample: SampleType::I16,
            rate: SESSION_RATE,
            channels: 2,
        },
        autoconvert: false,
        pair: InputPair::FIRST,
    },
    CaptureAttempt {
        format: StreamFormat {
            sample: SampleType::I16,
            rate: 44_100,
            channels: 2,
        },
        autoconvert: false,
        pair: InputPair::FIRST,
    },
];

/// The ways an input device's capture is tried before [`CAPTURE_ATTEMPTS`]
/// when it plays a pair other than 1-2, on a device whose mix format has
/// `channels` channels at `mix_rate`: all its channels as float, at the
/// session rate converted by Windows, then at its own rate without
/// conversion, since Windows' mix to stereo would lose the pair. None when
/// `saved` resolves to 1-2, which keeps the stereo attempts and the
/// stereo mix Windows has always made of such a device.
pub fn pair_attempts(saved: u16, channels: u16, mix_rate: u32) -> Vec<CaptureAttempt> {
    let (pair, _) = InputPair::resolve(saved, channels);
    if pair.index == 0 {
        return Vec::new();
    }
    [(SESSION_RATE, true), (mix_rate, false)]
        .into_iter()
        .filter(|&(rate, _)| is_supported_rate(rate))
        .map(|(rate, autoconvert)| CaptureAttempt {
            format: StreamFormat {
                sample: SampleType::F32,
                rate,
                channels,
            },
            autoconvert,
            pair,
        })
        .collect()
}

/// The attempt tried before [`CAPTURE_ATTEMPTS`] when the output a loopback
/// hears has `channels` channels: all of them as float at the session rate,
/// converted by Windows, for AudioSync to fold (S492), since Windows' own
/// fold to stereo comes out quieter. None up to two channels.
pub fn fold_attempts(channels: u16) -> Vec<CaptureAttempt> {
    if channels <= 2 {
        return Vec::new();
    }
    vec![CaptureAttempt {
        format: StreamFormat {
            sample: SampleType::F32,
            rate: SESSION_RATE,
            channels,
        },
        autoconvert: true,
        pair: InputPair::FIRST,
    }]
}

/// The channels of an input pair as the log shows them, numbered from 1.
pub fn describe_pair(pair: InputPair) -> String {
    if pair.is_mono() {
        format!("channel {}", pair.left + 1)
    } else {
        format!("channels {}-{}", pair.left + 1, pair.right + 1)
    }
}

/// Frames converted per step; bounds the converter's buffers.
pub(crate) const CONVERT_CHUNK: usize = 1024;

/// The network senders' feeds a capture is lent: each gets the same
/// equalized audio as the ring. The calibration's tap rides along: it fades
/// the music out of all of them and adds its test signal to the one path
/// its route names.
#[derive(Default)]
pub struct Feeds {
    pub airplay: Option<FeedLease>,
    pub cast: Option<CastLease>,
    pub calibration: Option<Arc<CalibrationTap>>,
}

impl Feeds {
    /// Hands `block` to the senders, after the calibration's fade, with the
    /// calibration's signal from `signal` added for the ring or one feed.
    fn push(&mut self, block: &mut [f32], frames: usize, arrived: Instant, signal: &mut i64) {
        let Feeds {
            airplay,
            cast,
            calibration,
        } = self;
        let mut push_airplay = |block: &[f32]| {
            if let Some(airplay) = airplay.as_mut() {
                airplay.push(block, frames, arrived);
            }
        };
        let mut push_cast = |block: &[f32]| {
            if let Some(cast) = cast.as_mut() {
                cast.push(block, frames);
            }
        };
        let Some(tap) = calibration.as_deref().filter(|tap| tap.is_active()) else {
            push_airplay(block);
            push_cast(block);
            return;
        };
        tap.fade_music(block);
        let sending = *signal >= 0;
        let route = tap.route();
        match route {
            Route::Ring => {
                push_airplay(block);
                push_cast(block);
                tap.add_signal(block, signal);
            }
            Route::AirPlay => {
                push_cast(block);
                tap.add_signal(block, signal);
                push_airplay(block);
            }
            Route::Cast => {
                push_airplay(block);
                tap.add_signal(block, signal);
                push_cast(block);
            }
        }
        // A network route's signal only starts in a block of silence
        // (`block_cursor`), so clearing it keeps the signal out of the ring.
        if sending && route != Route::Ring {
            block.fill(0.0);
        }
    }
}

/// Turns captured packets into interleaved stereo float at
/// [`SESSION_RATE`], equalizes them and writes them to the ring, and to the
/// AirPlay and Cast senders when they have their feeds.
///
/// The equalizer runs at the session rate, after any resampling, so it is
/// designed for [`SESSION_RATE`] whatever rate Windows captures at, and every
/// output and network speaker hears the same equalized audio. All buffers
/// are allocated by [`CaptureConverter::new`]; [`CaptureConverter::push`]
/// never allocates, locks or blocks, and neither do the equalizer and the
/// feeds.
pub struct CaptureConverter {
    format: StreamFormat,
    writer: RingWriter,
    equalizer: EqProcessor,
    /// The senders' feeds, lent for this capture.
    feeds: Feeds,
    /// From the capture rate to the session rate, when they differ.
    resampler: Option<Resampler>,
    /// One chunk of decoded samples, `channels` per frame.
    decoded: Box<[f32]>,
    /// One chunk in stereo.
    stereo: Box<[f32]>,
    /// Resampler output, stereo.
    resampled: Box<[f32]>,
    /// The channels that play as L and R.
    pair: InputPair,
    /// The speaker mask of a capture folded here instead of read by pair (S492).
    fold: Option<u32>,
    zero_runs: ZeroRuns,
    /// Where the holes found are published, for a capture that counts them.
    counters: Option<Arc<CaptureCounters>>,
}

impl CaptureConverter {
    /// The converter playing `pair`'s channels as L and R, instead of the
    /// first two.
    pub fn reading(mut self, pair: InputPair) -> CaptureConverter {
        self.pair = pair;
        self
    }

    /// Plays `pair`'s channels as L and R from the next packet on.
    #[cfg_attr(
        not(target_os = "linux"),
        allow(dead_code, reason = "only PipeWire's whole system has two pairs")
    )]
    pub fn read(&mut self, pair: InputPair) {
        self.pair = pair;
    }

    /// The converter folding every channel, placed by speaker mask `mask`,
    /// to stereo (S492), instead of reading a pair; `None` reads the pair.
    /// A fold's frames all go through the limiter as touched.
    #[cfg_attr(
        all(not(windows), not(test)),
        allow(dead_code, reason = "only the WASAPI loopback folds")
    )]
    pub fn folding(mut self, mask: Option<u32>) -> CaptureConverter {
        self.fold = mask;
        self.summing(mask.is_some())
    }

    /// The converter handing on sums of several channels or streams (a
    /// fold, a mix of apps, PipeWire's port links), every frame of which the
    /// limiter treats as touched (S492, S26).
    pub fn summing(mut self, summed: bool) -> CaptureConverter {
        self.equalizer.set_summed(summed);
        self
    }

    /// The converter publishing the [`ZeroHoles`] it finds to `counters`.
    #[cfg_attr(
        all(not(windows), not(test)),
        allow(dead_code, reason = "only the WASAPI loopback counts its packets")
    )]
    pub fn counting(mut self, counters: Arc<CaptureCounters>) -> CaptureConverter {
        self.counters = Some(counters);
        self
    }

    /// A converter for packets in `format`, writing through `writer` after
    /// `equalizer`, whose control half publishes settings designed for
    /// [`SESSION_RATE`], and handing the same audio to `feeds`.
    pub fn new(
        format: StreamFormat,
        writer: RingWriter,
        equalizer: EqProcessor,
        feeds: Feeds,
    ) -> Result<CaptureConverter, BackendError> {
        if format.channels == 0 || !is_supported_rate(format.rate) {
            return Err(BackendError::UnsupportedFormat);
        }
        let resampler = if format.rate == SESSION_RATE {
            None
        } else {
            Some(
                Resampler::new(format.rate, SESSION_RATE)
                    .map_err(|_| BackendError::UnsupportedFormat)?,
            )
        };
        let resampled_frames = (CONVERT_CHUNK as u64 * u64::from(SESSION_RATE))
            .div_ceil(u64::from(format.rate)) as usize
            + 2;
        Ok(CaptureConverter {
            format,
            writer,
            equalizer,
            feeds,
            resampler,
            decoded: vec![0.0; CONVERT_CHUNK * usize::from(format.channels)].into_boxed_slice(),
            stereo: vec![0.0; CONVERT_CHUNK * 2].into_boxed_slice(),
            resampled: vec![0.0; resampled_frames * 2].into_boxed_slice(),
            pair: InputPair::FIRST,
            fold: None,
            zero_runs: ZeroRuns::new(format.rate),
            counters: None,
        })
    }

    /// Converts one captured packet of `frames` frames and writes it to the
    /// ring. `data` holds the packet in the converter's format; only the
    /// whole frames it holds are used. A silent packet (Windows'
    /// `AUDCLNT_BUFFERFLAGS_SILENT`) writes `frames` frames of silence,
    /// whatever `data` holds; it still runs through the equalizer, so the
    /// filters ring out as they would on any quiet passage. The AirPlay
    /// sender gets the packet as audio that arrived now. However many writes
    /// the packet takes, the ring counts it as one block (S206), stamped
    /// with the time it closes on the core's clock (S207), so the outputs
    /// can follow the capture's clock.
    pub fn push(&mut self, data: &[u8], frames: usize, silent: bool) {
        self.push_marked(data, frames, silent, None);
    }

    /// Converts a chunk of a mix as [`CaptureConverter::push`] converts a
    /// packet of data; `filled` tells per frame whether every lane's share
    /// was flagged or filled silence, or no lane had a frame, for the zero
    /// holes.
    #[cfg_attr(
        not(windows),
        allow(dead_code, reason = "only the WASAPI loopback calls it")
    )]
    pub fn push_mixed(&mut self, data: &[u8], frames: usize, filled: &[bool]) {
        self.push_marked(data, frames, false, Some(filled));
    }

    fn push_marked(&mut self, data: &[u8], frames: usize, silent: bool, filled: Option<&[bool]>) {
        let arrived = Instant::now();
        let block = self.format.block_align();
        let frames = if silent {
            frames
        } else {
            frames.min(data.len() / block)
        };
        let channels = usize::from(self.format.channels);
        let mut signal = self.signal_cursor();
        let starts_signal = signal == 0;
        let mut written = 0;
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(CONVERT_CHUNK);
            if silent {
                self.stereo[..n * 2].fill(0.0);
                self.zero_runs.observe_silence(n);
            } else {
                let bytes = &data[done * block..(done + n) * block];
                decode(self.format.sample, bytes, &mut self.decoded[..n * channels]);
                let decoded = &self.decoded[..n * channels];
                let converted = match self.fold {
                    Some(mask) => {
                        fold_to_stereo(decoded, channels, mask, &mut self.stereo[..n * 2])
                    }
                    None => pair_to_stereo(decoded, channels, self.pair, &mut self.stereo[..n * 2]),
                };
                // A pair beyond the format's channels converts nothing: silence, not stale samples.
                self.stereo[converted * 2..n * 2].fill(0.0);
                let stereo = &self.stereo[..n * 2];
                match filled {
                    Some(filled) => self
                        .zero_runs
                        .observe_mixed(stereo, filled.get(done..done + n).unwrap_or(&[])),
                    None => self.zero_runs.observe(stereo),
                }
            }
            written += self.write_stereo(n, arrived, &mut signal);
            done += n;
        }
        if let Some(counters) = &self.counters {
            counters.publish_zero_holes(self.zero_runs.holes(), self.format.rate);
        }
        let closed = clock::now_ns();
        self.writer.end_block_at(closed);
        if starts_signal
            && written > 0
            && let Some(tap) = self.feeds.calibration.as_ref()
        {
            tap.signal_started(closed, written);
        }
    }

    /// Where this block's calibration signal starts, or -1 for none.
    fn signal_cursor(&self) -> i64 {
        self.feeds
            .calibration
            .as_ref()
            .filter(|tap| tap.is_active())
            .map_or(-1, |tap| tap.block_cursor())
    }

    /// Writes the first `frames` frames of `stereo`, resampled if needed and
    /// equalized, as part of the packet's block, and hands them to the
    /// AirPlay sender as audio that arrived at `arrived`. While a calibration
    /// runs, the music fades out of both and the signal from `signal` goes
    /// into the ring. The sender's newest timeline move goes on to the
    /// outputs at its ring frame (S281). Returns the frames written to the
    /// ring.
    fn write_stereo(&mut self, frames: usize, arrived: Instant, signal: &mut i64) -> usize {
        let CaptureConverter {
            writer,
            equalizer,
            feeds,
            resampler,
            stereo,
            resampled,
            ..
        } = self;
        let written = match resampler {
            None => {
                let block = &mut stereo[..frames * 2];
                equalizer.process(block);
                feeds.push(block, frames, arrived, signal);
                writer.write_part(block, frames);
                frames
            }
            Some(resampler) => {
                let input = &stereo[..frames * 2];
                let mut consumed = 0;
                let mut written = 0;
                while consumed < frames {
                    let (used, produced) = resampler.process(&input[consumed * 2..], resampled);
                    let block = &mut resampled[..produced * 2];
                    equalizer.process(block);
                    feeds.push(block, produced, arrived, signal);
                    writer.write_part(block, produced);
                    written += produced;
                    consumed += used;
                    if used == 0 && produced == 0 {
                        break;
                    }
                }
                written
            }
        };
        let end = writer.ring().frames_written();
        if let Some(moved) = feeds.airplay.as_mut().and_then(|feed| feed.take_move(end)) {
            writer.announce_move(moved);
        }
        written
    }
}

/// 100 ns units per second: the unit of packet positions.
pub(crate) const HNS_PER_SECOND: u64 = 10_000_000;

/// Packets whose positions are further apart than this, 5 ms, have a gap
/// between them; closer, it is the positions' own jitter.
const GAP_JUMP_HNS: u64 = 50_000;

/// With no packet for this long after the last frame's end, 25 ms (more than
/// a late packet but inside the readers' 50 ms dead band, S50), the capture
/// is in a gap.
const IDLE_AFTER_HNS: u64 = 250_000;

/// In a gap, silence is written up to this long before now, 10 ms, so a
/// packet that starts the audio again rarely finds its first frames filled
/// already.
pub(crate) const IDLE_LAG_HNS: u64 = 100_000;

/// The most silence one gap writes, 21 s: more than the longest delay (S176),
/// so after a longer stall (a PC that slept) every reader finds silence.
const MAX_FILL_SECONDS: u64 = 21;

/// Keeps the ring in real time across a loopback gap.
///
/// Process loopback delivers nothing while the captured audio is silent.
/// Without this the ring would stop while the outputs read on: an output
/// lined up with AirPlay speakers, 1.75 s behind, would go quiet a few
/// milliseconds into the pause (S53) and replay those 1.75 s when the audio
/// came back. So a packet whose position jumps past the end of the last one
/// (or that Windows marks as a discontinuity) gets silence for the time
/// between them, and while nothing comes, each wake of the capture loop
/// writes silence up to shortly before now. A packet that starts inside
/// silence written that way skips the frames already filled, except the
/// first packet after silence written since a [`GapFill::started`] open,
/// which follows it whole. Times are in
/// 100 ns units of the performance counter, as
/// `IAudioCaptureClient::GetBuffer` gives a packet's position. Never
/// allocates, locks or blocks.
pub struct GapFill {
    rate: u32,
    /// When the last packet that set the pace started; `None` before the
    /// first packet. The frames written count from here, so filling a long
    /// gap in many small steps never adds up rounding.
    anchor: Option<u64>,
    /// Frames written from `anchor` on.
    written: u64,
    /// Whether the frames written so far end with silence written while
    /// nothing came, and no packet has reached past it yet.
    filled: bool,
    /// Whether no packet has come since a [`GapFill::started`] tracker began.
    before_first: bool,
}

impl GapFill {
    /// A tracker for a capture at `rate`, before its first packet.
    pub fn new(rate: u32) -> GapFill {
        GapFill {
            rate,
            anchor: None,
            written: 0,
            filled: false,
            before_first: false,
        }
    }

    /// A tracker for a capture at `rate` that started at `now`: silence is
    /// written from then on while no packet comes, so a stream of a mix
    /// that never delivers keeps pace instead of holding the mix back.
    pub fn started(rate: u32, now: u64) -> GapFill {
        GapFill {
            rate,
            anchor: Some(now),
            written: 0,
            filled: true,
            before_first: true,
        }
    }

    /// A tracker at `rate` for a stream that takes over from this one's: it
    /// goes on where this one's frames end, and skips what it has from before.
    pub fn taken_over(&self, rate: u32, now: u64) -> GapFill {
        GapFill {
            before_first: false,
            ..GapFill::started(rate, self.end().unwrap_or(now))
        }
    }

    /// When the frame after the last one written is due.
    pub(crate) fn end(&self) -> Option<u64> {
        self.anchor
            .map(|anchor| anchor.saturating_add(self.length(self.written)))
    }

    /// Where a packet whose position Windows gave as `position` starts:
    /// right after the last frame written when Windows flags that position
    /// as wrong (`AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR`). `None`: nothing to
    /// go by, so the caller counts it as captured just now; a flagged first
    /// packet gets that only from [`GapFill::new`], while a tracker from
    /// [`GapFill::started`] places it at the open or the idle fill's end.
    pub fn packet_start(&self, position: u64, timestamp_error: bool) -> Option<u64> {
        if timestamp_error {
            return self.end();
        }
        (position != 0).then_some(position)
    }

    /// The pace starts again from a packet of `frames` frames at `start`.
    fn rebase(&mut self, start: u64, frames: usize) {
        self.anchor = Some(start);
        self.written = frames as u64;
    }

    /// The frames in `hns` at the capture rate, rounded down.
    fn frames_in(&self, hns: u64) -> u64 {
        (u128::from(hns) * u128::from(self.rate) / u128::from(HNS_PER_SECOND)) as u64
    }

    /// How long `frames` frames last, rounded down.
    fn length(&self, frames: u64) -> u64 {
        (u128::from(frames) * u128::from(HNS_PER_SECOND) / u128::from(self.rate.max(1))) as u64
    }

    fn max_fill(&self) -> u64 {
        MAX_FILL_SECONDS * u64::from(self.rate)
    }

    /// A packet of `frames` frames whose first frame was captured at
    /// `start`. Returns the silent frames to write before it, how many of
    /// its first frames to skip, and whether that silence stands for a jump
    /// in the packets' positions rather than the rest of a pause the capture
    /// was already filling. Each packet's own position counts, so the device
    /// clock's drift never adds up to a gap.
    pub fn packet(
        &mut self,
        start: u64,
        frames: usize,
        discontinuity: bool,
    ) -> (usize, usize, bool) {
        let packet_end = start.saturating_add(self.length(frames as u64));
        let filled = std::mem::take(&mut self.filled);
        let before_first = std::mem::take(&mut self.before_first);
        let Some(end) = self.end() else {
            self.rebase(start, frames);
            return (0, 0, false);
        };
        if start >= end {
            let gap = start - end;
            let fill = if filled || discontinuity || gap > GAP_JUMP_HNS {
                self.frames_in(gap).min(self.max_fill())
            } else {
                0
            };
            self.rebase(start, frames);
            return (fill as usize, 0, fill > 0 && !filled);
        }
        if filled && before_first {
            // Silence written before any packet stands for no audio, so the
            // first packet (a song's head) follows it whole.
            self.rebase(end, frames);
            return (0, 0, false);
        }
        if filled {
            // It starts inside the silence written while nothing came: its
            // frames up to the fill's end are there already. One that ends
            // inside the fill too is skipped whole, and the next late packet
            // still finds the fill.
            let skip = (self.frames_in(end - start) as usize).min(frames);
            if packet_end > end {
                self.rebase(start, frames);
            } else {
                self.filled = true;
            }
            return (0, skip, false);
        }
        self.rebase(start, frames);
        (0, 0, false)
    }

    /// No packet came, and it is `now`. Returns the silent frames to write:
    /// none until the capture is in a gap, then enough to reach shortly
    /// before now.
    pub fn idle(&mut self, now: u64) -> usize {
        let (Some(anchor), Some(end)) = (self.anchor, self.end()) else {
            return 0;
        };
        if !self.filled && now < end.saturating_add(IDLE_AFTER_HNS) {
            return 0;
        }
        let target = now.saturating_sub(IDLE_LAG_HNS);
        if target <= end {
            return 0;
        }
        // Counted from the anchor, so no step's rounding is ever lost.
        let wanted = self.frames_in(target - anchor).saturating_sub(self.written);
        if wanted == 0 {
            return 0;
        }
        let frames = wanted.min(self.max_fill());
        if frames < wanted {
            // A longer stall: the pace starts again from now.
            self.anchor = Some(target);
            self.written = 0;
        } else {
            self.written += frames;
        }
        self.filled = true;
        frames as usize
    }
}

/// What a loopback capture counts for the debug log's status line: the
/// frames Windows delivered, the packets it flagged as a discontinuity or
/// as silent, the silence [`GapFill`] put before a packet whose position
/// jumped, and the [`ZeroHoles`] its converter found. The silence written
/// while nothing comes is left out: process loopback delivers nothing
/// whenever its app is quiet. Written by the capture thread, read by the
/// status timer.
#[derive(Debug, Default)]
#[cfg_attr(
    all(not(windows), not(test)),
    allow(dead_code, reason = "only the WASAPI loopback counts its packets")
)]
pub struct CaptureCounters {
    captured: AtomicU64,
    discontinuities: AtomicU64,
    gap_fill_frames: AtomicU64,
    silent_packets: AtomicU64,
    zero_holes: AtomicU64,
    zero_hole_frames: AtomicU64,
    longest_zero_hole: AtomicU64,
    flagged_zero_holes: AtomicU64,
    /// The rate of the frames the holes count, for their length in ms.
    zero_hole_rate: AtomicU32,
}

#[cfg_attr(
    all(not(windows), not(test)),
    allow(dead_code, reason = "only the WASAPI loopback counts its packets")
)]
impl CaptureCounters {
    /// Counts a packet of `frames` frames, flagged as a discontinuity or
    /// not, that [`GapFill::packet`] put `fill` silent frames before, from a
    /// position jump when `jumped`. Never allocates, locks or blocks.
    pub fn count_packet(&self, frames: u32, discontinuity: bool, fill: usize, jumped: bool) {
        self.captured
            .fetch_add(u64::from(frames), Ordering::Relaxed);
        if discontinuity {
            self.discontinuities.fetch_add(1, Ordering::Relaxed);
        }
        // The rest of a pause's silence is no dropout: the app was quiet.
        if jumped && fill > 0 {
            self.gap_fill_frames
                .fetch_add(fill as u64, Ordering::Relaxed);
        }
    }

    /// Counts a packet Windows flagged as silent. Never allocates, locks or
    /// blocks.
    #[cfg_attr(
        not(windows),
        allow(dead_code, reason = "only the WASAPI loopback calls it")
    )]
    pub fn count_silent_packet(&self) {
        self.silent_packets.fetch_add(1, Ordering::Relaxed);
    }

    /// Publishes the holes found so far in frames at `rate`. Never
    /// allocates, locks or blocks. Separate relaxed stores: a status read can
    /// mix two pushes, which the next status line corrects (debug only).
    pub fn publish_zero_holes(&self, holes: ZeroHoles, rate: u32) {
        self.zero_holes.store(holes.holes, Ordering::Relaxed);
        self.zero_hole_frames.store(holes.frames, Ordering::Relaxed);
        self.longest_zero_hole
            .store(holes.longest, Ordering::Relaxed);
        self.zero_hole_rate.store(rate, Ordering::Relaxed);
        self.flagged_zero_holes
            .store(holes.flagged, Ordering::Relaxed);
    }

    /// The frames Windows delivered, without any silence filled.
    #[cfg(test)]
    pub fn frames_captured(&self) -> u64 {
        self.captured.load(Ordering::Relaxed)
    }

    /// The glitches counted so far.
    pub fn glitches(&self) -> CaptureGlitches {
        CaptureGlitches {
            discontinuities: self.discontinuities.load(Ordering::Relaxed),
            gap_fill_frames: self.gap_fill_frames.load(Ordering::Relaxed),
            silent_packets: self.silent_packets.load(Ordering::Relaxed),
            zero_holes: ZeroHoles {
                holes: self.zero_holes.load(Ordering::Relaxed),
                frames: self.zero_hole_frames.load(Ordering::Relaxed),
                longest: self.longest_zero_hole.load(Ordering::Relaxed),
                flagged: self.flagged_zero_holes.load(Ordering::Relaxed),
            },
            zero_hole_rate: self.zero_hole_rate.load(Ordering::Relaxed),
        }
    }
}

/// A capture's [`CaptureCounters`] as the status line shows them; zero for
/// a capture that doesn't count them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureGlitches {
    /// Packets Windows flagged as a discontinuity.
    pub discontinuities: u64,
    /// Silent frames put before a packet whose position jumped.
    pub gap_fill_frames: u64,
    /// Packets Windows flagged as silent; they come all along while an
    /// endpoint plays nothing.
    pub silent_packets: u64,
    pub zero_holes: ZeroHoles,
    /// The rate of `zero_holes`' frames; 0 before any was published.
    pub zero_hole_rate: u32,
}

impl CaptureGlitches {
    /// The longest zero hole in ms, 0 without a rate.
    pub fn longest_zero_hole_ms(&self) -> f64 {
        if self.zero_hole_rate == 0 {
            return 0.0;
        }
        self.zero_holes.longest as f64 * 1000.0 / f64::from(self.zero_hole_rate)
    }
}

/// The holes of exact digital silence a capture's stereo frames had inside
/// sound: runs of frames whose samples are all 0 that follow sound, end in
/// sound and last [`ZeroRuns::MIN_MS`] to [`ZeroRuns::MAX_MS`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ZeroHoles {
    pub holes: u64,
    pub frames: u64,
    /// The longest hole's frames.
    pub longest: u64,
    /// The holes that had frames of flagged or filled silence in them.
    pub flagged: u64,
}

/// Finds [`ZeroHoles`] in a capture's stereo frames as they pass. Plain
/// integers: never allocates, locks or blocks.
#[derive(Debug)]
pub struct ZeroRuns {
    min: usize,
    max: usize,
    /// Whether sound came since the last pause, so zeros now may be a hole.
    after_sound: bool,
    /// The zero frames since the last sound.
    run: usize,
    /// Whether the run holds flagged or filled silence.
    flagged: bool,
    holes: ZeroHoles,
}

impl ZeroRuns {
    /// The shortest hole counted: shorter zero runs are zero crossings.
    pub const MIN_MS: u32 = 5;
    /// The longest: anything longer is a pause, not a hole.
    pub const MAX_MS: u32 = 500;

    /// A finder for frames at `rate`.
    pub fn new(rate: u32) -> ZeroRuns {
        let frames = |ms: u32| (u64::from(rate) * u64::from(ms) / 1000) as usize;
        ZeroRuns {
            min: frames(Self::MIN_MS).max(1),
            max: frames(Self::MAX_MS),
            after_sound: false,
            run: 0,
            flagged: false,
            holes: ZeroHoles::default(),
        }
    }

    /// Looks at interleaved stereo frames that came as data.
    pub fn observe(&mut self, stereo: &[f32]) {
        for frame in stereo.as_chunks::<2>().0 {
            if frame[0] == 0.0 && frame[1] == 0.0 {
                self.zeros(1, false);
            } else {
                self.sound();
            }
        }
    }

    /// Looks at interleaved stereo frames of a mix, `filled` telling per
    /// frame whether every lane's share was flagged or filled silence.
    pub fn observe_mixed(&mut self, stereo: &[f32], filled: &[bool]) {
        for (frame, &filled) in stereo.as_chunks::<2>().0.iter().zip(filled) {
            if frame[0] == 0.0 && frame[1] == 0.0 {
                self.zeros(1, filled);
            } else {
                self.sound();
            }
        }
    }

    /// Looks at `frames` frames of flagged or filled silence.
    pub fn observe_silence(&mut self, frames: usize) {
        self.zeros(frames, true);
    }

    fn zeros(&mut self, frames: usize, flagged: bool) {
        if !self.after_sound {
            return;
        }
        self.run += frames;
        self.flagged |= flagged;
        if self.run > self.max {
            self.after_sound = false;
            self.run = 0;
            self.flagged = false;
        }
    }

    fn sound(&mut self) {
        if self.run >= self.min {
            self.holes.holes += 1;
            self.holes.frames += self.run as u64;
            self.holes.longest = self.holes.longest.max(self.run as u64);
            if self.flagged {
                self.holes.flagged += 1;
            }
        }
        self.after_sound = true;
        self.run = 0;
        self.flagged = false;
    }

    /// The holes found so far.
    pub fn holes(&self) -> ZeroHoles {
        self.holes
    }
}

/// Decodes little-endian samples into floats in -1.0..=1.0.
pub(crate) fn decode(sample: SampleType, bytes: &[u8], out: &mut [f32]) {
    match sample {
        SampleType::F32 => {
            for (value, raw) in out.iter_mut().zip(bytes.as_chunks::<4>().0) {
                *value = f32::from_le_bytes(*raw);
            }
        }
        SampleType::I16 => {
            for (value, raw) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
                *value = f32::from(i16::from_le_bytes(*raw)) / 32_768.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use audiosync_airplay::clock::SenderClock;
    use audiosync_airplay::stream::{Stream, StreamConfig};
    use audiosync_core::eq::{EqSettings, equalizer};
    use audiosync_core::reader::{Correction, Reader, tolerance_frames};
    use audiosync_core::ring::Ring;

    use super::*;
    use crate::audio::airplay::FeedSlot;
    use crate::audio::outputs::EndpointProperties;
    use crate::audio::process::tests::{desktop, entry};
    use crate::audio::routing::EndpointVolume;

    /// AudioSync's process ID in [`desktop`].
    const OWN_PID: u32 = 400;

    fn app(root_pid: u32) -> SourceId {
        SourceId::App { root_pid }
    }

    fn input_reading(
        index: u32,
        id: &str,
        name: Option<&str>,
        enumerator: &str,
    ) -> EndpointReading {
        EndpointReading {
            index,
            id: Ok(id.to_owned()),
            properties: Ok(EndpointProperties {
                name: name.map(str::to_owned),
                enumerator: Some(enumerator.to_owned()),
                ..EndpointProperties::default()
            }),
        }
    }

    // covers: S355
    #[test]
    fn input_devices_are_offered_by_name_with_hands_free_ones_marked() {
        let readings = vec![
            input_reading(0, "usb", Some("Microphone (USB Audio)"), "USB"),
            input_reading(
                1,
                "hf",
                Some("Headset (Example Buds Hands-Free)"),
                "BTHHFENUM",
            ),
            input_reading(2, "line", Some("Line In (Realtek Audio)"), "HDAUDIO"),
            input_reading(3, "nameless", None, "SWD"),
            input_reading(4, "blank", Some("  "), "SWD"),
            EndpointReading {
                index: 5,
                id: Err("IMMDevice::GetId failed (0x80070490)".to_owned()),
                properties: Ok(EndpointProperties::default()),
            },
            EndpointReading {
                index: 6,
                id: Ok("array".to_owned()),
                properties: Err("IMMDevice::OpenPropertyStore failed".to_owned()),
            },
        ];
        let offered: Vec<(SourceId, String, bool)> = input_sources(readings)
            .into_iter()
            .map(|source| {
                assert!(source.executable.is_empty());
                (source.id, source.name, source.hands_free)
            })
            .collect();
        let input = |id: &str, name: &str| {
            (
                SourceId::Input {
                    endpoint_id: id.to_owned(),
                },
                name.to_owned(),
                id == "hf",
            )
        };
        assert_eq!(
            offered,
            [
                input("array", "array"),
                input("blank", "blank"),
                input("hf", "Headset (Example Buds Hands-Free)"),
                input("line", "Line In (Realtek Audio)"),
                input("usb", "Microphone (USB Audio)"),
                input("nameless", "nameless"),
            ]
        );
    }

    // covers: S355
    #[test]
    fn an_input_device_is_captured_from_its_endpoint_not_by_process_loopback() {
        let source = SourceId::Input {
            endpoint_id: "usb".to_owned(),
        };
        assert_eq!(
            decide_capture(&source, OWN_PID, &ProcessTable::default(), &BTreeMap::new()),
            Ok(CaptureTarget::Input {
                endpoint_id: "usb".to_owned(),
                pair: 0,
            })
        );
        assert_eq!(
            decide_activation(&source, OWN_PID, &desktop()),
            Err(BackendError::NotAnApp)
        );
        assert_eq!(
            decide_capture(
                &SourceId::WholeSystem,
                OWN_PID,
                &desktop(),
                &BTreeMap::new()
            ),
            Ok(CaptureTarget::Loopback(Activation {
                mode: LoopbackMode::ExcludeTree,
                target_pid: OWN_PID,
            }))
        );
    }

    // covers: S14
    #[test]
    fn an_input_device_is_captured_with_the_pair_saved_for_it() {
        let pairs = BTreeMap::from([("interface".to_owned(), 1)]);
        let input = |id: &str| SourceId::Input {
            endpoint_id: id.to_owned(),
        };
        assert_eq!(
            decide_capture(&input("interface"), OWN_PID, &desktop(), &pairs),
            Ok(CaptureTarget::Input {
                endpoint_id: "interface".to_owned(),
                pair: 1,
            })
        );
        assert_eq!(
            decide_capture(&input("usb"), OWN_PID, &desktop(), &pairs),
            Ok(CaptureTarget::Input {
                endpoint_id: "usb".to_owned(),
                pair: 0,
            })
        );
    }

    // covers: S14
    #[test]
    fn pair_attempts_capture_every_channel_and_leave_one_two_to_the_stereo_mix() {
        assert!(pair_attempts(0, 8, 48_000).is_empty());
        assert!(
            pair_attempts(4, 8, 48_000).is_empty(),
            "8 channels have 4 pairs"
        );
        let attempts = pair_attempts(1, 8, 44_100);
        let third_and_fourth = InputPair {
            index: 1,
            left: 2,
            right: 3,
        };
        assert_eq!(
            attempts,
            [
                CaptureAttempt {
                    format: StreamFormat {
                        sample: SampleType::F32,
                        rate: SESSION_RATE,
                        channels: 8,
                    },
                    autoconvert: true,
                    pair: third_and_fourth,
                },
                CaptureAttempt {
                    format: StreamFormat {
                        sample: SampleType::F32,
                        rate: 44_100,
                        channels: 8,
                    },
                    autoconvert: false,
                    pair: third_and_fourth,
                },
            ]
        );
    }

    // covers: S14
    #[test]
    fn a_converter_reading_a_pair_plays_its_two_channels() {
        let format = StreamFormat {
            sample: SampleType::F32,
            rate: SESSION_RATE,
            channels: 4,
        };
        let (ring, writer) = session_ring_after_lead_in();
        let mut converter = new_converter(format, writer)
            .expect("float at the session rate is accepted")
            .reading(InputPair {
                index: 1,
                left: 2,
                right: 3,
            });
        converter.push(
            &f32_bytes(&[0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8]),
            2,
            false,
        );
        assert_eq!(out(&ring, &mut converter, 2), [0.3, 0.4, 0.7, 0.8]);
    }

    // covers: S492
    #[test]
    fn a_loopback_of_a_surround_output_captures_every_channel_first() {
        assert!(fold_attempts(2).is_empty());
        assert!(fold_attempts(1).is_empty());
        let attempts = fold_attempts(8);
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].format.channels, 8);
        assert_eq!(attempts[0].format.rate, SESSION_RATE);
        assert!(attempts[0].autoconvert);
    }

    // covers: S492
    #[test]
    fn a_folding_converter_plays_stereo_on_seven_one_at_its_own_level() {
        let format = StreamFormat {
            sample: SampleType::F32,
            rate: SESSION_RATE,
            channels: 8,
        };
        let (ring, writer) = session_ring_after_lead_in();
        let mut converter = new_converter(format, writer)
            .expect("float at the session rate is accepted")
            .folding(Some(0x63F));
        let frames = [
            [0.5, -0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            [0.25, 0.125, 0.0, 0.9, 0.0, 0.0, 0.0, 0.0],
        ];
        converter.push(&f32_bytes(frames.as_flattened()), 2, false);
        assert_eq!(out(&ring, &mut converter, 2), [0.5, -0.5, 0.25, 0.125]);
    }

    // covers: S492, S26
    #[test]
    fn a_hot_seven_one_fold_never_leaves_over_full_scale_with_the_equalizer_off() {
        let format = StreamFormat {
            sample: SampleType::F32,
            rate: SESSION_RATE,
            channels: 8,
        };
        let (ring, writer) = session_ring_after_lead_in();
        let mut converter = new_converter(format, writer)
            .expect("float at the session rate is accepted")
            .folding(Some(0x63F));
        // Every channel at -3 dBFS: L and R each sum four of them, about +9 dBFS.
        let hot = vec![0.708_f32; 8 * 480];
        converter.push(&f32_bytes(&hot), 480, false);
        let played = out(&ring, &mut converter, 480);
        let peak = played.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
        assert!(peak <= 1.0, "the fold left at {peak}");
    }

    // covers: S10
    #[test]
    fn the_whole_system_excludes_audiosyncs_own_tree() {
        let activation = decide_activation(&SourceId::WholeSystem, OWN_PID, &desktop());
        assert_eq!(
            activation,
            Ok(Activation {
                mode: LoopbackMode::ExcludeTree,
                target_pid: OWN_PID,
            })
        );
    }

    // covers: S10
    #[test]
    fn the_whole_system_needs_no_process_snapshot() {
        let activation = decide_activation(&SourceId::WholeSystem, 7, &ProcessTable::default());
        assert_eq!(
            activation,
            Ok(Activation {
                mode: LoopbackMode::ExcludeTree,
                target_pid: 7,
            })
        );
    }

    fn render(id: &str, is_default: bool, active_pids: &[u32]) -> EndpointAudio {
        EndpointAudio {
            id: id.to_owned(),
            name: id.to_owned(),
            is_default,
            virtual_device: false,
            volume: Some(EndpointVolume {
                muted: false,
                level: 1.0,
                hands_free: false,
            }),
            active_pids: active_pids.to_vec(),
            silent_pids: Vec::new(),
            mix_pids: Vec::new(),
        }
    }

    fn route(audio: &[EndpointAudio], local: &[&str], named: Option<&str>) -> Option<String> {
        full_route(audio, local, named).map(|route| route.endpoint)
    }

    fn full_route(
        audio: &[EndpointAudio],
        local: &[&str],
        named: Option<&str>,
    ) -> Option<SystemRoute> {
        let local: Vec<String> = local.iter().map(|id| (*id).to_owned()).collect();
        system_route(audio, OWN_PID, &desktop(), &local, named, &[])
    }

    // covers: S480
    #[test]
    fn the_whole_system_is_captured_from_the_default_endpoint_whatever_plays_where() {
        let audio = [
            render("speakers", true, &[]),
            render("cable", false, &[200, 201]),
        ];
        assert_eq!(
            full_route(&audio, &[], None),
            Some(SystemRoute {
                endpoint: "speakers".to_owned(),
                apps: vec![200, 201],
                players: None,
            }),
        );
        let quiet = [render("speakers", true, &[]), render("cable", false, &[])];
        assert_eq!(route(&quiet, &[], None).as_deref(), Some("speakers"));
        assert_eq!(route(&[render("cable", false, &[])], &[], None), None);
    }

    // covers: S480
    #[test]
    fn a_named_endpoint_stands_in_for_the_default() {
        let mut cable = render("cable-id", false, &[]);
        cable.name = "Cable".to_owned();
        let audio = [render("speakers", true, &[500]), cable];
        assert_eq!(
            full_route(&audio, &[], Some("Cable")),
            Some(SystemRoute {
                endpoint: "cable-id".to_owned(),
                apps: vec![500],
                players: None,
            }),
        );
        assert_eq!(
            route(&audio, &[], Some("cable-id")).as_deref(),
            Some("cable-id")
        );
        assert_eq!(route(&audio, &[], Some("gone")), None);
    }

    // covers: S480
    #[test]
    fn an_app_on_another_endpoint_is_captured_by_its_own_process_loopback() {
        let mut headphones = render("headphones", false, &[500]);
        headphones.silent_pids = vec![500];
        let audio = [
            render("speakers", true, &[]),
            render("cable", false, &[200]),
            headphones,
        ];
        assert_eq!(
            full_route(&audio, &[], None),
            Some(SystemRoute {
                endpoint: "speakers".to_owned(),
                apps: vec![200, 500],
                players: None,
            }),
        );
        // The browser's helper plays on the speakers: its tree can't be
        // taken on its own without the cable's sound twice.
        let mut cable = render("cable", false, &[200]);
        cable.silent_pids = vec![200];
        let shared = [render("speakers", true, &[202]), cable];
        assert_eq!(full_route(&shared, &[], None), None);
    }

    // covers: S480, S486
    #[test]
    fn an_app_left_out_for_a_call_neither_joins_the_route_nor_ends_it() {
        // The browser (200) plays the call on the headphones while its
        // helper (202) is still on the endpoint.
        let audio = [
            render("speakers", true, &[202]),
            render("headphones", false, &[200, 500]),
        ];
        assert_eq!(
            system_route(&audio, OWN_PID, &desktop(), &[], None, &[200, 202]),
            Some(SystemRoute {
                endpoint: "speakers".to_owned(),
                apps: vec![500],
                players: Some(Vec::new()),
            }),
        );
    }

    // covers: S480
    #[test]
    fn an_app_that_plays_on_what_it_records_from_an_endpoint_is_left_out() {
        // An equalizer (600) records the cable, the user's default, and
        // plays it on the speakers, as on the CI runners in run 50318029127;
        // `beside` plays on the cable and 500 on the speakers on its own.
        let relay = |default: bool, beside: u32, sounding: bool| {
            let mut cable = render("cable", default, &[600, beside]);
            let mut speakers = render("speakers", false, &[600, 500]);
            if sounding {
                cable.mix_pids = vec![600];
            } else {
                cable.silent_pids = vec![600, beside];
                speakers.silent_pids = vec![600];
            }
            [cable, speakers]
        };
        for sounding in [true, false] {
            assert_eq!(
                full_route(&relay(true, 202, sounding), &[], None),
                Some(SystemRoute {
                    endpoint: "cable".to_owned(),
                    apps: vec![500],
                    players: None,
                }),
            );
            // S469 moved the default to a silent endpoint, and AudioSync's
            // copy plays on the cable.
            let [cable, speakers] = relay(false, OWN_PID, sounding);
            let moved = [render("stand-in", true, &[200]), cable, speakers];
            assert_eq!(
                full_route(&moved, &[], None),
                Some(SystemRoute {
                    endpoint: "stand-in".to_owned(),
                    apps: vec![500],
                    players: None,
                }),
            );
        }
        // A game silent on the default while it plays on the headphones
        // records nothing: it still plays on the endpoint.
        let mut speakers = render("speakers", true, &[700]);
        speakers.silent_pids = vec![700];
        let mut headphones = render("headphones", false, &[700]);
        headphones.mix_pids = vec![700];
        assert_eq!(full_route(&[speakers, headphones], &[], None), None);
        // Nor does one whose music is all the default plays while its
        // voice plays on the headset.
        let mut speakers = render("speakers", true, &[700]);
        speakers.mix_pids = vec![700];
        let headset = render("headset", false, &[700, 500]);
        assert_eq!(full_route(&[speakers, headset], &[], None), None);
    }

    // covers: S480
    #[test]
    fn a_call_on_the_captured_endpoint_has_the_apps_there_heard_on_their_own() {
        // A call (700) on the default with the browser's helper (202), as
        // under S470's fallback, where no switch moved the call away.
        let audio = |there: &[u32]| {
            [
                render("speakers", true, there),
                render("headset", false, &[500]),
            ]
        };
        let route = |there: &[u32], call: &[u32]| {
            system_route(&audio(there), OWN_PID, &desktop(), &[], None, call)
        };
        let players = |there: &[u32], call: &[u32]| route(there, call).and_then(|r| r.players);
        assert_eq!(
            route(&[202, 700], &[700]),
            Some(SystemRoute {
                endpoint: "speakers".to_owned(),
                apps: vec![500],
                players: Some(vec![202]),
            }),
        );
        assert_eq!(players(&[700], &[700]), Some(Vec::new()), "the call alone");
        assert_eq!(players(&[202, 700], &[]), None, "no call");
        assert_eq!(players(&[202], &[700]), None, "the call elsewhere");
        // Trees that overlap would be heard twice, and the terminal's
        // holds AudioSync: the endpoint stays heard.
        assert_eq!(players(&[200, 202, 700], &[700]), None);
        assert_eq!(players(&[300, 700], &[700]), None);
    }

    // covers: S480, S485
    #[test]
    fn a_call_beside_audiosyncs_copy_on_the_endpoint_has_every_app_heard_on_its_own() {
        // The default is back on the speakers, where the copy still plays:
        // the helper (202) has moved there, 500 not yet.
        let audio = [
            render("speakers", true, &[202]),
            render("cable", false, &[202, 500]),
        ];
        let local = ["speakers".to_owned()];
        let players = |audio: &[EndpointAudio], left_out: &[u32]| {
            system_route(audio, OWN_PID, &desktop(), &local, None, left_out)
                .map(|route| (route.apps, route.players))
        };
        let own = Some((Vec::new(), Some(vec![202, 500])));
        assert_eq!(players(&audio, &[700]), own, "before the call sounds");
        assert_eq!(players(&audio, &[]), None, "no call");
        let overlapping = [render("speakers", true, &[200, 202, 700])];
        assert_eq!(players(&overlapping, &[700]), None);
    }

    // covers: S480, S485
    #[test]
    fn a_relay_left_out_for_recording_a_cable_is_no_call_on_the_endpoint() {
        // An equalizer (600) records the cable's recording side, so it is
        // left out as a call, and the cable it plays from to the speakers.
        let audio = |call: &[u32]| {
            let mut there = vec![600, 202];
            there.extend(call);
            let mut cable = render("cable", true, &there);
            cable.mix_pids = vec![600];
            [cable, render("speakers", false, &[600])]
        };
        let players = |call: &[u32], left_out: &[u32]| {
            system_route(&audio(call), OWN_PID, &desktop(), &[], None, left_out)
                .and_then(|route| route.players)
        };
        assert_eq!(players(&[], &[600]), None);
        assert_eq!(players(&[700], &[600, 700]), Some(vec![202]));
    }

    // covers: S480
    #[test]
    fn the_app_that_started_audiosync_playing_elsewhere_keeps_process_loopback() {
        // The terminal's tree holds AudioSync, so taken on its own it would
        // bring back what AudioSync plays.
        let elsewhere = [
            render("speakers", true, &[]),
            render("cable", false, &[300]),
        ];
        assert_eq!(full_route(&elsewhere, &[], None), None);
        let both = [
            render("speakers", true, &[]),
            render("cable", false, &[200, 300]),
        ];
        assert_eq!(full_route(&both, &[], None), None);
        // A list without AudioSync can't show that a tree leaves it out.
        let browser = [
            render("speakers", true, &[]),
            render("cable", false, &[200]),
        ];
        assert_eq!(
            system_route(&browser, OWN_PID, &ProcessTable::default(), &[], None, &[]),
            None,
        );
        // On the endpoint itself only the endpoint is captured, with no tree.
        let there = [
            render("speakers", true, &[300]),
            render("cable", false, &[]),
        ];
        assert_eq!(
            full_route(&there, &[], None),
            Some(SystemRoute {
                endpoint: "speakers".to_owned(),
                apps: Vec::new(),
                players: None,
            }),
        );
    }

    // covers: S480
    #[test]
    fn audiosyncs_tree_does_not_count_as_playing() {
        let audio = [
            render("cable", false, &[200, OWN_PID]),
            render("speakers", true, &[OWN_PID, 401]),
        ];
        assert_eq!(
            full_route(&audio, &[], Some("speakers")),
            Some(SystemRoute {
                endpoint: "speakers".to_owned(),
                apps: vec![200],
                players: None,
            }),
        );
    }

    // covers: S480
    #[test]
    fn an_app_at_the_level_of_another_endpoints_mix_is_playing() {
        // Alone, an app's level is the endpoint's level; beside a quieter
        // app, the loudest one's is. AudioSync reads it too where its own
        // copy is silent, since its process loopback taps every endpoint.
        let processes = desktop();
        for (players, mix) in [
            (vec![200], vec![200]),
            (vec![200, 500], vec![500]),
            (vec![200], vec![200, OWN_PID]),
        ] {
            let mut headphones = render("headphones", false, &players);
            headphones.active_pids.push(OWN_PID);
            headphones.mix_pids = mix;
            let audio = [render("speakers", true, &[]), headphones];
            assert_eq!(
                full_route(&audio, &[], None),
                Some(SystemRoute {
                    endpoint: "speakers".to_owned(),
                    apps: players,
                    players: None,
                }),
            );
            let playing: Vec<&str> = playing_endpoints(&audio, OWN_PID, &processes)
                .map(|endpoint| endpoint.id.as_str())
                .collect();
            assert_eq!(playing, ["headphones"]);
        }
    }

    // covers: S480
    #[test]
    fn a_local_output_on_that_endpoint_keeps_process_loopback() {
        let mut audio = [
            render("speakers", true, &[200]),
            render("cable", false, &[]),
        ];
        assert_eq!(route(&audio, &["speakers"], None), None);
        assert_eq!(route(&audio, &["cable"], None).as_deref(), Some("speakers"));
        // Its volume is undone by the capture, not left to process loopback.
        audio[0].volume = None;
        assert_eq!(route(&audio, &[], None).as_deref(), Some("speakers"));
    }

    // covers: S380
    #[test]
    fn an_app_includes_its_own_tree() {
        assert_eq!(
            decide_activation(&app(200), OWN_PID, &desktop()),
            Ok(Activation {
                mode: LoopbackMode::IncludeTree,
                target_pid: 200,
            })
        );
    }

    // covers: S380
    #[test]
    fn audiosync_picked_by_mistake_is_refused() {
        assert_eq!(
            decide_activation(&app(OWN_PID), OWN_PID, &desktop()),
            Err(BackendError::OwnProcess)
        );
    }

    // covers: S380
    #[test]
    fn audiosync_is_refused_even_when_the_snapshot_misses_it() {
        assert_eq!(
            decide_activation(&app(OWN_PID), OWN_PID, &ProcessTable::default()),
            Err(BackendError::OwnProcess)
        );
    }

    // covers: S380
    #[test]
    fn a_process_audiosync_started_is_refused() {
        assert_eq!(
            decide_activation(&app(401), OWN_PID, &desktop()),
            Err(BackendError::OwnProcess)
        );
    }

    // covers: S380
    #[test]
    fn the_app_that_started_audiosync_is_refused() {
        let table = desktop();
        assert_eq!(
            decide_activation(&app(300), OWN_PID, &table),
            Err(BackendError::ContainsAudioSync)
        );
        assert_eq!(
            decide_activation(&app(100), OWN_PID, &table),
            Err(BackendError::ContainsAudioSync),
            "explorer started the terminal that started AudioSync"
        );
    }

    // covers: S380
    #[test]
    fn a_vanished_app_is_gone() {
        assert_eq!(
            decide_activation(&app(4242), OWN_PID, &desktop()),
            Err(BackendError::SourceGone)
        );
    }

    // covers: S380
    #[test]
    fn the_idle_and_system_processes_are_not_apps() {
        let table = desktop();
        assert_eq!(
            decide_activation(&app(IDLE_PID), OWN_PID, &table),
            Err(BackendError::NotAnApp)
        );
        assert_eq!(
            decide_activation(&app(SYSTEM_PID), OWN_PID, &table),
            Err(BackendError::NotAnApp)
        );
    }

    // covers: S380
    #[test]
    fn an_old_parent_id_reused_by_audiosync_does_not_block_an_app() {
        // The app's creator exited and AudioSync, started later, got its ID.
        let table = ProcessTable::new([
            entry(50, 400, Some(5), "player.exe"),
            entry(400, 1, Some(9), "audiosync.exe"),
        ]);
        assert_eq!(
            decide_activation(&app(50), 400, &table),
            Ok(Activation {
                mode: LoopbackMode::IncludeTree,
                target_pid: 50,
            })
        );
    }

    /// Explorer (100) started a terminal (300) that started AudioSync (400),
    /// which started a helper (401). Explorer's creator (90) exited long ago,
    /// and a player that Explorer started later got its ID; `player_created`
    /// is when, if known.
    fn reused_explorer_parent(player_created: Option<u64>) -> ProcessTable {
        ProcessTable::new([
            entry(90, 100, player_created, "player.exe"),
            entry(100, 90, Some(10), "explorer.exe"),
            entry(300, 100, Some(30), "terminal.exe"),
            entry(400, 300, Some(40), "audiosync.exe"),
            entry(401, 400, Some(41), "helper.exe"),
        ])
    }

    // covers: S380
    #[test]
    fn an_app_that_got_the_id_of_an_exited_ancestor_can_be_captured() {
        let table = reused_explorer_parent(Some(60));
        assert_eq!(
            decide_activation(&app(90), OWN_PID, &table),
            Ok(Activation {
                mode: LoopbackMode::IncludeTree,
                target_pid: 90,
            })
        );
        let sources = source_list(&table, &[90], None, OWN_PID);
        assert_eq!(sources.len(), 2, "offered: {sources:?}");
        assert_eq!(sources[1].id, app(90));
    }

    // covers: S10, S380
    #[test]
    fn audiosyncs_real_ancestors_and_children_stay_refused() {
        let table = reused_explorer_parent(Some(60));
        for (pid, refusal) in [
            (300, BackendError::ContainsAudioSync),
            (100, BackendError::ContainsAudioSync),
            (401, BackendError::OwnProcess),
            (4242, BackendError::SourceGone),
        ] {
            assert_eq!(
                decide_activation(&app(pid), OWN_PID, &table),
                Err(refusal),
                "{pid}"
            );
        }
    }

    // covers: S380
    #[test]
    fn an_app_that_may_be_an_ancestor_is_refused() {
        // The player can't be opened, so whether it started after Explorer
        // is unknown.
        let table = reused_explorer_parent(None);
        assert_eq!(
            decide_activation(&app(90), OWN_PID, &table),
            Err(BackendError::ContainsAudioSync)
        );
        assert_eq!(source_list(&table, &[90], None, OWN_PID).len(), 1);
    }

    // covers: S380
    #[test]
    fn an_app_that_got_the_id_of_audiosyncs_exited_launcher_can_be_captured() {
        // AudioSync's launcher (300) exited, and a player started after
        // AudioSync got its ID.
        let table = ProcessTable::new([
            entry(100, 90, Some(10), "explorer.exe"),
            entry(300, 100, Some(50), "player.exe"),
            entry(400, 300, Some(40), "audiosync.exe"),
        ]);
        assert_eq!(
            decide_activation(&app(300), 400, &table),
            Ok(Activation {
                mode: LoopbackMode::IncludeTree,
                target_pid: 300,
            })
        );
    }

    // covers: S380
    #[test]
    fn no_app_is_captured_while_audiosync_is_missing_from_the_snapshot() {
        let table = ProcessTable::new([entry(200, 100, Some(20), "player.exe")]);
        assert_eq!(
            decide_activation(&app(200), OWN_PID, &table),
            Err(BackendError::ContainsAudioSync)
        );
        assert_eq!(source_list(&table, &[200], None, OWN_PID).len(), 1);
        assert!(decide_activation(&SourceId::WholeSystem, OWN_PID, &table).is_ok());
    }

    // covers: S380
    #[test]
    fn display_names_drop_the_extension_and_capitalize() {
        assert_eq!(display_name("spotify.exe"), "Spotify");
        assert_eq!(display_name("Browser.EXE"), "Browser");
        assert_eq!(display_name("vlc"), "Vlc");
        assert_eq!(display_name(".exe"), ".exe");
        assert_eq!(display_name(""), "");
        assert_eq!(display_name("é.exe"), "É");
    }

    // covers: S211 (the whole system's entry)
    #[test]
    fn the_source_list_starts_with_the_whole_system() {
        let sources = source_list(&desktop(), &[], None, OWN_PID);
        assert_eq!(
            sources,
            vec![SourceInfo {
                id: SourceId::WholeSystem,
                name: WHOLE_SYSTEM_NAME.to_owned(),
                executable: String::new(),
                channels: 0,
                hands_free: false,
            }]
        );
    }

    // covers: S380
    #[test]
    fn an_app_with_several_audio_processes_is_listed_once_by_its_top_process() {
        let sources = source_list(&desktop(), &[202, 201, 200], None, OWN_PID);
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[1].id, app(200));
        assert_eq!(sources[1].name, "Browser");
        assert_eq!(sources[1].executable, "browser.exe");
    }

    // covers: S380
    #[test]
    fn audiosync_its_helpers_and_its_ancestors_are_not_offered() {
        let sources = source_list(&desktop(), &[OWN_PID, 401, 300, 100], None, OWN_PID);
        assert_eq!(sources.len(), 1, "{sources:?}");
    }

    // covers: S380
    #[test]
    fn sessions_of_processes_that_quit_are_skipped() {
        let sources = source_list(&desktop(), &[9999, 0], None, OWN_PID);
        assert_eq!(sources.len(), 1);
    }

    fn mix_table() -> ProcessTable {
        ProcessTable::new([
            entry(10, 1, None, "player.exe"),
            entry(11, 10, None, "player-helper.exe"),
            entry(20, 1, None, "browser.exe"),
            entry(30, 1, None, "game.exe"),
            entry(99, 1, None, "audiosync.exe"),
        ])
    }

    fn include(target_pid: u32) -> Activation {
        Activation {
            mode: LoopbackMode::IncludeTree,
            target_pid,
        }
    }

    // covers: S242
    #[test]
    fn several_apps_are_one_loopback_each_and_audiosync_or_a_quit_app_is_skipped() {
        let table = mix_table();
        let mix = |root_pids: Vec<u32>| {
            decide_capture(
                &SourceId::Apps {
                    root_pids,
                    executables: Vec::new(),
                },
                99,
                &table,
                &BTreeMap::new(),
            )
        };
        assert_eq!(
            mix(vec![10, 20, 10]),
            Ok(CaptureTarget::Mix(vec![include(10), include(20)]))
        );
        assert_eq!(
            mix(vec![10, 99, 555]),
            Ok(CaptureTarget::Mix(vec![include(10)])),
            "AudioSync and an app that quit are left out; one app left is still a mix, which others can join"
        );
        assert_eq!(mix(vec![555]), Err(BackendError::SourceGone));
        assert_eq!(mix(vec![99]), Err(BackendError::OwnProcess));
        let many: Vec<u32> = (1000..1100).collect();
        let table = ProcessTable::new(
            many.iter()
                .map(|&pid| entry(pid, 1, None, "app.exe"))
                .chain([entry(99, 1, None, "audiosync.exe")]),
        );
        let Ok(CaptureTarget::Mix(activations)) = decide_capture(
            &SourceId::Apps {
                root_pids: many,
                executables: Vec::new(),
            },
            99,
            &table,
            &BTreeMap::new(),
        ) else {
            panic!("a mix");
        };
        assert_eq!(activations.len(), MAX_MIX_APPS);
    }

    // covers: S242
    #[test]
    fn an_only_these_mix_takes_in_later_instances_of_its_apps_with_a_session() {
        let table = ProcessTable::new([
            entry(10, 1, None, "player.exe"),
            entry(12, 1, None, "Player.exe"),
            entry(20, 1, None, "browser.exe"),
            entry(99, 1, None, "audiosync.exe"),
        ]);
        let chosen = ["player.exe".to_owned()];
        assert_eq!(
            decide_apps_capture(&table, &[12, 20, 99], 99, &[10], &chosen),
            Ok(CaptureTarget::Mix(vec![include(10), include(12)])),
            "a second player with a session joins; the browser isn't chosen"
        );
        assert_eq!(
            decide_apps_capture(&table, &[12], 99, &[555], &chosen),
            Ok(CaptureTarget::Mix(vec![include(12)])),
            "the first instance quit, a later one carries on"
        );
        assert_eq!(
            decide_apps_capture(&table, &[20], 99, &[555], &chosen),
            Err(BackendError::SourceGone)
        );
    }

    // covers: S242
    #[test]
    fn all_except_mixes_every_other_app_with_a_session_and_never_audiosync() {
        let table = mix_table();
        let sessions = [10, 20, 30, 99];
        let excluded = ["BROWSER.exe".to_owned()];
        assert_eq!(apps_except(&table, &sessions, 99, &excluded), vec![30, 10]);
        assert_eq!(
            decide_except_capture(&table, &sessions, 99, &excluded),
            CaptureTarget::Mix(vec![include(30), include(10)])
        );
        assert_eq!(
            decide_except_capture(&table, &[20], 99, &excluded),
            CaptureTarget::Mix(Vec::new()),
            "with no other app it is a mix of none, which writes silence"
        );
        assert_eq!(
            decide_activation(
                &SourceId::AppsExcept {
                    executables: Vec::new()
                },
                99,
                &table
            ),
            Err(BackendError::NotAnApp)
        );
    }

    // covers: S211 (the whole system first, then the apps)
    #[test]
    fn apps_are_sorted_by_name() {
        let table = ProcessTable::new([
            entry(10, 1, None, "zebra.exe"),
            entry(20, 1, None, "Alpha.exe"),
            entry(30, 1, None, "mid.exe"),
            entry(99, 1, None, "audiosync.exe"),
        ]);
        let names: Vec<String> = source_list(&table, &[10, 20, 30], None, 99)
            .into_iter()
            .map(|source| source.name)
            .collect();
        assert_eq!(names, ["All System Audio", "Alpha", "Mid", "Zebra"]);
    }

    // covers: S12
    #[test]
    fn only_apps_with_a_taskbar_window_are_offered_as_the_mac_offers_regular_apps() {
        let table = ProcessTable::new([
            entry(1, 0, None, "wininit.exe"),
            entry(3, 0, None, "svchost.exe"),
            entry(5, 1, None, "dwm.exe"),
            entry(10, 0, None, "explorer.exe"),
            entry(20, 10, None, "Discord.exe"),
            entry(21, 20, None, "Discord.exe"),
            entry(30, 10, None, "Spotify.exe"),
            entry(40, 10, None, "steam.exe"),
            entry(41, 40, None, "steamwebhelper.exe"),
            entry(50, 3, None, "sunshine.exe"),
            entry(60, 10, None, "Voicemod.exe"),
            entry(70, 10, None, "Taskmgr.exe"),
            entry(80, 10, None, "ATK HUB.exe"),
            entry(90, 3, None, "PhoneExperienceHost.exe"),
            entry(99, 3, None, "audiosync.exe"),
        ]);
        // Steam's window belongs to its web helper; the rest play from the tray.
        let sessions = [5, 10, 21, 30, 40, 41, 50, 60, 80, 90];
        let windows = [10, 20, 30, 41, 70];
        let names: Vec<String> = source_list(&table, &sessions, Some(&windows), 99)
            .into_iter()
            .map(|source| source.name)
            .collect();
        assert_eq!(names, ["All System Audio", "Discord", "Spotify", "Steam"]);
    }

    // covers: S476
    #[test]
    fn a_picker_host_and_another_audiosync_are_not_offered_as_the_mac_leaves_out_its_own_bundle_id()
    {
        let table = ProcessTable::new([
            entry(3, 0, None, "svchost.exe"),
            entry(10, 0, None, "explorer.exe"),
            entry(20, 10, None, "WhatsApp.Root.exe"),
            entry(30, 3, None, "PickerHost.exe"),
            entry(40, 10, None, "AudioSync.exe"),
            entry(60, 10, None, "Spotify.exe"),
            entry(99, 10, None, "audiosync.exe"),
        ]);
        let names: Vec<String> = source_list(&table, &[60], Some(&[20, 30, 40, 60]), 99)
            .into_iter()
            .map(|source| source.name)
            .collect();
        assert_eq!(names, ["All System Audio", "Spotify", "WhatsApp.Root"]);
    }

    // covers: S476
    #[test]
    fn apps_show_the_name_they_give_themselves_read_once_per_executable() {
        use std::sync::atomic::{AtomicUsize, Ordering as Counted};
        let table = ProcessTable::new([
            entry(10, 0, None, "explorer.exe"),
            entry(20, 10, None, "WhatsApp.Root.exe"),
            entry(50, 10, None, "ms-teams.exe"),
            entry(60, 10, None, "Spotify.exe"),
            entry(70, 10, None, "vlc.exe"),
            entry(99, 10, None, "audiosync.exe"),
        ]);
        let reads = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&reads);
        let read: NameReader = Arc::new(move |pid| {
            counted.fetch_add(1, Counted::SeqCst);
            match pid {
                20 => Some("WhatsApp".to_owned()),
                50 => Some(" Teams ".to_owned()),
                60 => Some("  ".to_owned()),
                _ => None,
            }
        });
        let listed = source_list(&table, &[60], Some(&[20, 50, 60, 70]), 99);
        let mut names = AppNames::default();
        names.ask(&listed, &read);
        names.wait();
        let mut sources = listed.clone();
        name_apps(&mut sources, &names);
        let shown: Vec<&str> = sources.iter().map(|source| source.name.as_str()).collect();
        assert_eq!(
            shown,
            ["All System Audio", "Spotify", "Teams", "Vlc", "WhatsApp"]
        );
        names.ask(&listed, &read);
        names.wait();
        assert_eq!(
            reads.load(Counted::SeqCst),
            4,
            "a later listing reads no name again"
        );
        assert_eq!(names.label("MS-Teams.exe"), "Teams");
        assert_eq!(names.label("vlc.exe"), "Vlc");
    }

    // covers: S380
    #[test]
    fn a_running_app_is_found_without_an_audio_session() {
        let browser = SourceInfo {
            id: app(200),
            name: "Browser".to_owned(),
            executable: "browser.exe".to_owned(),
            channels: 0,
            hands_free: false,
        };
        let table = desktop();
        assert_eq!(
            running_app(&table, 200, "browser.exe"),
            Some(browser.clone())
        );
        assert_eq!(
            running_app(&table, 202, "browser.exe"),
            Some(browser.clone()),
            "a helper leads to the app's top process"
        );
        assert_eq!(
            running_app(&table, 4242, "browser.exe"),
            Some(browser),
            "an app that started again has a new process ID"
        );
    }

    // covers: S380
    #[test]
    fn a_process_id_that_another_program_got_is_not_the_app() {
        let table = desktop();
        assert_eq!(running_app(&table, 300, "player.exe"), None);
        assert_eq!(running_app(&table, 4242, "player.exe"), None);
    }

    // covers: S355
    #[test]
    fn the_first_capture_attempt_needs_no_conversion() {
        let first = CAPTURE_ATTEMPTS[0];
        assert_eq!(first.format.sample, SampleType::F32);
        assert_eq!(first.format.rate, SESSION_RATE);
        assert_eq!(first.format.channels, 2);
    }

    // covers: S16 (every attempt is stereo at a rate in the supported range)
    #[test]
    fn every_capture_attempt_is_stereo_at_a_supported_rate() {
        for attempt in CAPTURE_ATTEMPTS {
            assert_eq!(attempt.format.channels, 2);
            assert!(is_supported_rate(attempt.format.rate));
        }
    }

    #[test]
    fn block_align_counts_bytes_per_frame() {
        let format = StreamFormat {
            sample: SampleType::I16,
            rate: 44_100,
            channels: 2,
        };
        assert_eq!(format.block_align(), 4);
        assert_eq!(CAPTURE_ATTEMPTS[0].format.block_align(), 8);
    }

    fn session_ring() -> (Arc<Ring>, RingWriter) {
        let ring = Ring::for_rate(SESSION_RATE).expect("48 kHz is supported");
        let writer = ring.writer().expect("a new ring has a writer");
        (ring, writer)
    }

    /// Frames of silence [`session_ring_after_lead_in`] writes before the
    /// audio under test; see [`newest`].
    const LEAD_IN: u64 = 1;

    /// A session ring whose writer has already written [`LEAD_IN`] frames of
    /// silence, straight to the ring, so a converter made with it sees only
    /// the packets a test pushes.
    fn session_ring_after_lead_in() -> (Arc<Ring>, RingWriter) {
        let (ring, mut writer) = session_ring();
        writer.write(&[0.0; 2 * LEAD_IN as usize], LEAD_IN as usize);
        (ring, writer)
    }

    /// A converter whose equalizer is off, as it starts.
    fn new_converter(
        format: StreamFormat,
        writer: RingWriter,
    ) -> Result<CaptureConverter, BackendError> {
        let (_control, processor) = equalizer();
        CaptureConverter::new(format, writer, processor, Feeds::default())
    }

    /// Settings that only raise the level, by `preamp_db`: flat bands pass
    /// audio unchanged, so the preamp alone shows in the output.
    fn preamp_only(preamp_db: f64) -> EqSettings {
        EqSettings {
            enabled: true,
            preamp_db,
            ..EqSettings::default()
        }
    }

    /// The `frames` frames pushed last, once silence has pushed them through
    /// the equalizer limiter's delay (S26).
    fn out(ring: &Arc<Ring>, converter: &mut CaptureConverter, frames: usize) -> Vec<f32> {
        let held = audiosync_core::eq::lookahead_frames(f64::from(SESSION_RATE));
        converter.push(&[], held, true);
        newest(ring, frames)
    }

    fn f32_bytes(samples: &[f32]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    /// Reads the newest `frames` frames of the ring, through a new reader at
    /// a delay of `frames`. A new reader primes only on a read that finds
    /// more frames written than its delay, at `W - De` (S45), so it never
    /// reads frame 0: the ring must hold more than `frames`, and a test that
    /// reads back everything it wrote starts from
    /// [`session_ring_after_lead_in`].
    fn newest(ring: &Arc<Ring>, frames: usize) -> Vec<f32> {
        let mut reader = Reader::new(Arc::clone(ring), SESSION_RATE);
        let mut out = vec![0.0; frames * 2];
        let report = reader.read(&mut out, frames, frames as i64, 0);
        assert_eq!(
            (report.correction, report.copied),
            (Correction::Prime, frames),
            "the read primes and copies all {frames} frames, which needs more than \
             {frames} written ({} are)",
            ring.frames_written()
        );
        out
    }

    // covers: S232
    #[test]
    fn a_calibration_silences_the_music_and_adds_its_signal_from_a_block_start() {
        let (ring, writer) = session_ring_after_lead_in();
        let (_control, processor) = equalizer();
        let tap = Arc::new(CalibrationTap::new());
        let feeds = Feeds {
            calibration: Some(Arc::clone(&tap)),
            ..Feeds::default()
        };
        let mut converter =
            CaptureConverter::new(CAPTURE_ATTEMPTS[0].format, writer, processor, feeds).unwrap();
        let music = f32_bytes(&[0.5; 960]);
        tap.engage();
        // 30 ms of music fade out over the first 20.
        for _ in 0..3 {
            converter.push(&music, 480, false);
        }
        assert!(newest(&ring, 480).iter().all(|s| *s == 0.0));
        assert_eq!(tap.played_at_ns(), None);
        tap.play();
        let before = clock::now_ns();
        converter.push(&music, 480, false);
        let signal = audiosync_core::calibrate::signal(SESSION_RATE).unwrap();
        let heard = newest(&ring, 480);
        assert!((0..480).all(|i| heard[2 * i] == signal[i] && heard[2 * i + 1] == signal[i]));
        let played = tap
            .played_at_ns()
            .expect("the block carried the signal's start");
        assert!(
            played + 10_000_000 >= before,
            "stamped when its block closed"
        );
    }

    // covers: S232, S241
    #[test]
    fn a_signal_for_a_network_speaker_stays_out_of_the_ring_and_waits_for_silence() {
        let (ring, writer) = session_ring_after_lead_in();
        let (_control, processor) = equalizer();
        let tap = Arc::new(CalibrationTap::new());
        let feeds = Feeds {
            calibration: Some(Arc::clone(&tap)),
            ..Feeds::default()
        };
        let mut converter =
            CaptureConverter::new(CAPTURE_ATTEMPTS[0].format, writer, processor, feeds).unwrap();
        let music = f32_bytes(&[0.5; 960]);
        tap.set_route(Route::Cast);
        tap.engage();
        tap.play();
        converter.push(&music, 480, false);
        assert_eq!(
            tap.played_at_ns(),
            None,
            "the music still fades: the signal waits"
        );
        for _ in 0..4 {
            converter.push(&music, 480, false);
        }
        assert!(
            tap.played_at_ns().is_some(),
            "it started once the music was out"
        );
        assert!(newest(&ring, 480 * 3).iter().all(|s| *s == 0.0));
    }

    // covers: S232 (the Windows host; network speakers stay silent during a single run)
    #[test]
    fn a_signal_for_a_local_output_leaves_the_network_feeds_silent() {
        use audiosync_cast::audio::audio_ring;

        use crate::audio::cast::CastFeed;
        let clock = SenderClock::new(std::time::Instant::now());
        let (_stream, input) =
            Stream::new(StreamConfig::default(), clock, std::time::Instant::now());
        let airplay = FeedSlot::new(input);
        let mut cast = CastFeed::new();
        let (writer, mut cast_heard) = audio_ring(96_000);
        assert!(cast.hand(Some(writer)));
        let (ring, writer) = session_ring_after_lead_in();
        let (_control, processor) = equalizer();
        let tap = Arc::new(CalibrationTap::new());
        let feeds = Feeds {
            airplay: Some(airplay.lease().expect("the feed is free")),
            cast: Some(cast.slot().lease().expect("the tap is free")),
            calibration: Some(Arc::clone(&tap)),
        };
        let mut converter =
            CaptureConverter::new(CAPTURE_ATTEMPTS[0].format, writer, processor, feeds).unwrap();
        let music = f32_bytes(&[0.5; 960]);
        tap.engage();
        for _ in 0..3 {
            converter.push(&music, 480, false);
        }
        let airplay_sound = airplay.sound_seconds();
        let mut bytes = Vec::new();
        cast_heard.read_into(&mut bytes, cast_heard.available());
        tap.play();
        let mut ring_heard = false;
        // The whole 0.75 s signal.
        for _ in 0..80 {
            converter.push(&music, 480, false);
            ring_heard |= newest(&ring, 480).iter().any(|s| *s != 0.0);
        }
        assert!(ring_heard, "the signal plays on the ring");
        assert_eq!(airplay.sound_seconds(), airplay_sound, "AirPlay gets none");
        bytes.clear();
        let frames = cast_heard.read_into(&mut bytes, cast_heard.available());
        assert!(frames >= 480 * 75, "{frames} frames reached Cast");
        assert!(bytes.iter().all(|b| *b == 0), "Cast gets only silence");
    }

    // covers: S16 (stereo float at the session rate reaches the ring unchanged)
    #[test]
    fn float_stereo_at_the_session_rate_is_written_unchanged() {
        let (ring, writer) = session_ring_after_lead_in();
        let mut converter = new_converter(CAPTURE_ATTEMPTS[0].format, writer).unwrap();
        let samples: Vec<f32> = (0..3000).map(|i| (i as f32 / 3000.0) - 0.5).collect();
        converter.push(&f32_bytes(&samples), 1500, false);
        assert_eq!(ring.frames_written(), LEAD_IN + 1500);
        assert_eq!(out(&ring, &mut converter, 1500), samples);
    }

    // covers: S355
    #[test]
    fn sixteen_bit_samples_are_scaled_to_float() {
        let (ring, writer) = session_ring_after_lead_in();
        let format = StreamFormat {
            sample: SampleType::I16,
            rate: SESSION_RATE,
            channels: 2,
        };
        let mut converter = new_converter(format, writer).unwrap();
        let samples: [i16; 4] = [i16::MIN, 16_384, 0, -16_384];
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        converter.push(&bytes, 2, false);
        assert_eq!(out(&ring, &mut converter, 2), [-1.0, 0.5, 0.0, -0.5]);
    }

    // covers: S16
    #[test]
    fn a_silent_packet_writes_silence_whatever_its_data() {
        let (ring, writer) = session_ring_after_lead_in();
        let mut converter = new_converter(CAPTURE_ATTEMPTS[0].format, writer).unwrap();
        converter.push(&f32_bytes(&[0.25; 8]), 4, false);
        converter.push(&f32_bytes(&[0.75; 8]), 4, true);
        assert_eq!(ring.frames_written(), LEAD_IN + 8);
        let out = out(&ring, &mut converter, 8);
        assert_eq!(&out[..8], &[0.25; 8]);
        assert_eq!(&out[8..], &[0.0; 8]);
    }

    // covers: S14
    #[test]
    fn a_mono_capture_feeds_both_channels() {
        let (ring, writer) = session_ring_after_lead_in();
        let format = StreamFormat {
            sample: SampleType::F32,
            rate: SESSION_RATE,
            channels: 1,
        };
        let mut converter = new_converter(format, writer).unwrap();
        converter.push(&f32_bytes(&[0.1, 0.2, 0.3]), 3, false);
        assert_eq!(
            out(&ring, &mut converter, 3),
            [0.1, 0.1, 0.2, 0.2, 0.3, 0.3]
        );
    }

    // covers: S16
    #[test]
    fn a_short_packet_writes_only_its_whole_frames() {
        let (ring, writer) = session_ring();
        let mut converter = new_converter(CAPTURE_ATTEMPTS[0].format, writer).unwrap();
        let mut bytes = f32_bytes(&[0.5; 6]);
        bytes.truncate(bytes.len() - 1);
        converter.push(&bytes, 10, false);
        assert_eq!(ring.frames_written(), 2);
    }

    // covers: S16
    #[test]
    fn a_long_packet_is_converted_in_chunks() {
        let (ring, writer) = session_ring_after_lead_in();
        let mut converter = new_converter(CAPTURE_ATTEMPTS[0].format, writer).unwrap();
        let frames = CONVERT_CHUNK * 3 + 17;
        let samples: Vec<f32> = (0..frames * 2)
            .map(|i| (i % 1000) as f32 / 1000.0)
            .collect();
        converter.push(&f32_bytes(&samples), frames, false);
        assert_eq!(ring.frames_written(), LEAD_IN + frames as u64);
        assert_eq!(out(&ring, &mut converter, frames), samples);
    }

    // covers: S355
    #[test]
    fn a_44_1_khz_capture_is_resampled_to_the_session_rate() {
        let (ring, writer) = session_ring();
        let format = CAPTURE_ATTEMPTS[3].format;
        assert_eq!(format.rate, 44_100);
        let mut converter = new_converter(format, writer).unwrap();
        // One second of a 1 kHz tone at half scale, in 441-frame packets.
        let mut fed = 0usize;
        for _ in 0..100 {
            let bytes: Vec<u8> = (fed..fed + 441)
                .flat_map(|i| {
                    let phase = i as f64 * 1000.0 / 44_100.0;
                    let value = (0.5 * (phase * std::f64::consts::TAU).sin() * 32_767.0) as i16;
                    let [lo, hi] = value.to_le_bytes();
                    [lo, hi, lo, hi]
                })
                .collect();
            converter.push(&bytes, 441, false);
            fed += 441;
        }
        let written = ring.frames_written() as i64;
        assert!(
            (written - 48_000).abs() <= 2,
            "wrote {written} frames for one second"
        );
        let out = newest(&ring, 24_000);
        let peak = out.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        assert!((0.45..0.55).contains(&peak), "peak {peak}");
        assert!(out.iter().all(|s| s.is_finite()));
    }

    // covers: S206
    /// The outputs' lead covers the capture's blocks (S206): a packet the
    /// converter writes in pieces, in conversion chunks or as the resampler
    /// hands them out, is one block, and a short packet after it (what a gap
    /// fill left of it) leaves the larger block in view.
    #[test]
    fn a_packet_written_in_pieces_is_one_block_for_the_outputs_lead() {
        for format in [CAPTURE_ATTEMPTS[0].format, CAPTURE_ATTEMPTS[3].format] {
            let (ring, writer) = session_ring();
            let mut converter = new_converter(format, writer).unwrap();
            let align = format.block_align();
            // More than two conversion chunks.
            let frames = CONVERT_CHUNK * 2 + 157;
            converter.push(&vec![0u8; frames * align], frames, false);
            let packet = usize::try_from(ring.frames_written()).unwrap();
            assert!(packet > CONVERT_CHUNK * 2, "{} Hz: {packet}", format.rate);
            assert_eq!(ring.block_frames(), packet, "{} Hz", format.rate);
            converter.push(&vec![0u8; 37 * align], 37, false);
            assert_eq!(ring.block_frames(), packet, "{} Hz", format.rate);
        }
    }

    /// Every packet's block, a gap fill's silence included, is stamped with
    /// W and the time it closed on the core's clock (S207); a packet that
    /// wrote nothing leaves the newest stamp as it was.
    // covers: S207
    #[test]
    fn each_packet_and_gap_fill_is_stamped_as_its_block_closes() {
        let (ring, writer) = session_ring();
        let mut converter = new_converter(CAPTURE_ATTEMPTS[0].format, writer).unwrap();
        assert_eq!(ring.stamp(), None);
        let before = clock::now_ns();
        converter.push(&f32_bytes(&[0.25; 960]), 480, false);
        let first = ring.stamp().expect("the packet's block is stamped");
        assert_eq!(first.written, 480);
        assert!(first.time_ns >= before && first.time_ns <= clock::now_ns());
        converter.push(&[], 480, true);
        let fill = ring.stamp().expect("the gap fill's block is stamped");
        assert_eq!(fill.written, 960);
        assert!(fill.time_ns >= first.time_ns);
        converter.push(&[], 0, false);
        assert_eq!(ring.stamp(), Some(fill));
    }

    // covers: S16
    #[test]
    fn a_rate_outside_the_supported_range_is_refused() {
        let (_ring, writer) = session_ring();
        let format = StreamFormat {
            sample: SampleType::F32,
            rate: 4_000,
            channels: 2,
        };
        assert!(matches!(
            new_converter(format, writer),
            Err(BackendError::UnsupportedFormat)
        ));
    }

    /// An input device playing a pair other than 1-2 at 8 or 384 kHz is
    /// captured at its own rate and converted to the session rate; a rate
    /// just outside gets no attempt.
    // covers: S16
    #[test]
    fn an_input_device_from_8_to_384_khz_is_captured_at_its_own_rate() {
        for rate in [8_000, 384_000] {
            let own = pair_attempts(1, 4, rate)
                .into_iter()
                .find(|attempt| !attempt.autoconvert)
                .expect("an attempt at the device's own rate");
            assert_eq!(own.format.rate, rate);
            let (ring, writer) = session_ring();
            let mut converter = new_converter(own.format, writer).unwrap();
            let frames = rate as usize;
            converter.push(&f32_bytes(&vec![0.25; frames * 4]), frames, false);
            let written = ring.frames_written() as i64;
            assert!(
                (written - 48_000).abs() <= 2,
                "{rate} Hz: wrote {written} frames for one second"
            );
        }
        for rate in [7_999, 384_001] {
            assert_eq!(pair_attempts(1, 4, rate).len(), 1, "{rate} Hz");
        }
    }

    // covers: S386
    #[test]
    fn a_format_without_channels_is_refused() {
        let (_ring, writer) = session_ring();
        let format = StreamFormat {
            sample: SampleType::F32,
            rate: SESSION_RATE,
            channels: 0,
        };
        assert!(matches!(
            new_converter(format, writer),
            Err(BackendError::UnsupportedFormat)
        ));
    }

    // covers: S31
    #[test]
    fn the_equalizer_applies_from_the_next_packet() {
        let (ring, writer) = session_ring_after_lead_in();
        let (mut control, processor) = equalizer();
        let mut converter = CaptureConverter::new(
            CAPTURE_ATTEMPTS[0].format,
            writer,
            processor,
            Feeds::default(),
        )
        .unwrap();
        converter.push(&f32_bytes(&[0.25; 8]), 4, false);
        assert_eq!(
            out(&ring, &mut converter, 4),
            [0.25; 8],
            "off, audio passes unchanged"
        );

        control.set_settings(preamp_only(6.0));
        // Past the 10 ms on ramp (S28) and the limiter's 2 ms delay (S26).
        converter.push(&f32_bytes(&[0.25; 1920]), 960, false);
        converter.push(&f32_bytes(&[0.25; 8]), 4, false);
        let raised = 0.25 * 10f32.powf(6.0 / 20.0);
        for sample in newest(&ring, 4) {
            assert!((sample - raised).abs() < 1e-4, "{sample} is {raised}");
        }
    }

    // covers: S30
    #[test]
    fn a_resampled_capture_is_equalized_at_the_session_rate() {
        let (ring, writer) = session_ring();
        let (mut control, processor) = equalizer();
        control.set_settings(preamp_only(-6.0));
        let format = CAPTURE_ATTEMPTS[3].format;
        let mut converter =
            CaptureConverter::new(format, writer, processor, Feeds::default()).unwrap();
        // A tenth of a second of a 1 kHz tone at half scale.
        let bytes: Vec<u8> = (0..4410)
            .flat_map(|i| {
                let phase = f64::from(i) * 1000.0 / 44_100.0;
                let value = (0.5 * (phase * std::f64::consts::TAU).sin() * 32_767.0) as i16;
                let [lo, hi] = value.to_le_bytes();
                [lo, hi, lo, hi]
            })
            .collect();
        converter.push(&bytes, 4410, false);
        let out = newest(&ring, 2400);
        let peak = out.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        assert!((0.22..0.28).contains(&peak), "peak {peak}");
    }

    /// 100 ns units per millisecond, as packet positions count.
    const HNS_PER_MS: u64 = 10_000;

    // covers: S398
    #[test]
    fn a_loopback_gap_keeps_the_ring_in_real_time_so_nothing_from_before_it_plays_after_it() {
        let (ring, writer) = session_ring();
        let (_control, processor) = equalizer();
        let mut converter = CaptureConverter::new(
            CAPTURE_ATTEMPTS[0].format,
            writer,
            processor,
            Feeds::default(),
        )
        .unwrap();
        let mut gaps = GapFill::new(SESSION_RATE);
        // An output lined up with an AirPlay speaker: L = 1750 ms.
        let mut reader = Reader::new(Arc::clone(&ring), SESSION_RATE);
        let (delay, tolerance) = (84_000, tolerance_frames(SESSION_RATE));
        let mut out = vec![0.0_f32; 480 * 2];
        let mut played = Vec::new();
        // 10 ms steps: 3 s of audio, a 2 s gap in which Windows delivers
        // nothing and the loop wakes once a period, then 3 s of other audio.
        for step in 0..800_u64 {
            let start = step * 10 * HNS_PER_MS;
            let level = match step {
                0..300 => Some(0.5),
                300..500 => None,
                _ => Some(0.25),
            };
            match level {
                Some(level) => {
                    let (fill, skip, _) = gaps.packet(start, 480, false);
                    if fill > 0 {
                        converter.push(&[], fill, true);
                    }
                    let frames = 480 - skip;
                    converter.push(&f32_bytes(&vec![level; frames * 2]), frames, false);
                }
                None => {
                    let fill = gaps.idle(start + 10 * HNS_PER_MS);
                    if fill > 0 {
                        converter.push(&[], fill, true);
                    }
                }
            }
            reader.read(&mut out, 480, delay, tolerance);
            played.push(out.clone());
        }
        for (step, block) in played.iter().enumerate().take(470).skip(300) {
            assert!(
                block.iter().all(|s| *s == 0.5),
                "step {step}: the output plays on until the gap reaches it"
            );
        }
        for (step, block) in played.iter().enumerate().skip(480) {
            assert!(
                !block.contains(&0.5),
                "step {step}: audio from before the gap plays again"
            );
        }
        assert!(
            played[700].iter().all(|s| *s == 0.25),
            "the audio after the gap plays 1.75 s after it came"
        );
    }

    // covers: S18
    #[test]
    fn a_loopback_that_delivers_nothing_past_the_grace_period_writes_only_silence() {
        use audiosync_core::policy::capture::PLAYING_GRACE;
        let (ring, writer) = session_ring();
        let mut converter = new_converter(CAPTURE_ATTEMPTS[0].format, writer).unwrap();
        let mut gaps = GapFill::new(SESSION_RATE);
        // 1 s of audio, then no packet for 2 s longer than the grace period
        // after which the Mac would blame the permission, a wake every 10 ms.
        let audio_steps = 100_u64;
        let quiet_steps = (PLAYING_GRACE as u64 + 2) * 100;
        for step in 0..audio_steps {
            gaps.packet(step * 10 * HNS_PER_MS, 480, false);
            converter.push(&f32_bytes(&[0.5; 480 * 2]), 480, false);
        }
        let before = ring.frames_written();
        for step in audio_steps..audio_steps + quiet_steps {
            let fill = gaps.idle((step + 1) * 10 * HNS_PER_MS);
            if fill > 0 {
                converter.push(&[], fill, true);
            }
        }
        let filled = ring.frames_written() - before;
        let grace = PLAYING_GRACE as u64 * u64::from(SESSION_RATE);
        assert!(filled > grace, "{filled} frames, the ring keeps pace");
        let silent = (PLAYING_GRACE as usize + 1) * SESSION_RATE as usize;
        assert!(
            newest(&ring, silent).iter().all(|s| *s == 0.0),
            "no frame of the quiet span carries a sample other than zero"
        );
    }

    // covers: S16
    #[test]
    fn contiguous_packets_need_no_silence_whatever_their_jitter() {
        let mut gaps = GapFill::new(SESSION_RATE);
        let mut start = 0;
        for jitter in [0_i64, 3_000, -2_000, 20_000, -40_000, 0] {
            let at = (start as i64 + jitter) as u64;
            assert_eq!(gaps.packet(at, 480, false), (0, 0, false), "{jitter}");
            start += 10 * HNS_PER_MS;
        }
        // A late packet's wake isn't a gap yet.
        assert_eq!(gaps.idle(start + 20 * HNS_PER_MS), 0);
    }

    // covers: S332
    #[test]
    fn a_jump_or_a_discontinuity_gets_silence_for_the_time_between() {
        let mut gaps = GapFill::new(SESSION_RATE);
        gaps.packet(0, 480, false);
        // 10 ms later than the last packet's end: 480 frames of silence.
        assert_eq!(gaps.packet(20 * HNS_PER_MS, 480, false), (480, 0, true));
        // 2 ms, marked as a discontinuity: 96 frames.
        assert_eq!(gaps.packet(32 * HNS_PER_MS, 480, true), (96, 0, true));
        // A PC that slept: at most 21 s.
        assert_eq!(
            gaps.packet(3_600_000 * HNS_PER_MS, 480, false),
            (21 * 48_000, 0, true)
        );
    }

    // covers: S332
    #[test]
    fn a_packet_whose_position_windows_flags_follows_the_last_one() {
        let mut gaps = GapFill::new(SESSION_RATE);
        gaps.packet(100 * HNS_PER_MS, 480, false);
        // Flagged 20 ms late: no silence.
        let start = gaps.packet_start(130 * HNS_PER_MS, true).unwrap();
        assert_eq!(gaps.packet(start, 480, false), (0, 0, false));
        // Flagged 20 ms early: the pace stays, so the next packet on time
        // needs no silence either.
        let start = gaps.packet_start(100 * HNS_PER_MS, true).unwrap();
        assert_eq!(gaps.packet(start, 480, false), (0, 0, false));
        assert_eq!(gaps.packet(130 * HNS_PER_MS, 480, false), (0, 0, false));
    }

    // covers: S332, S398
    #[test]
    fn an_idle_wake_two_hours_on_writes_21_s_and_keeps_pace_from_now() {
        let mut gaps = GapFill::new(SESSION_RATE);
        gaps.packet(0, 480, false);
        assert_eq!(gaps.idle(50 * HNS_PER_MS), 1_440);
        // The PC slept two hours: the first wake after it writes 21 s.
        let woke = 2 * 3_600_000 * HNS_PER_MS;
        assert_eq!(gaps.idle(woke), 21 * 48_000);
        // Then only the time since, with nothing for the rest of the gap.
        assert_eq!(gaps.idle(woke + 10 * HNS_PER_MS), 480);
        assert_eq!(gaps.idle(woke + 30 * HNS_PER_MS), 960);
        // The silence ends 10 ms before the last wake: a packet from there
        // on follows it with no gap.
        assert_eq!(
            gaps.packet(woke + 20 * HNS_PER_MS, 480, false),
            (0, 0, false)
        );
    }

    // covers: S229
    #[test]
    fn the_counters_see_each_discontinuity_and_the_silence_a_jump_puts_in() {
        let mut gaps = GapFill::new(SESSION_RATE);
        let counters = CaptureCounters::default();
        let mut packet = |start: u64, discontinuity: bool| {
            let (fill, _, jumped) = gaps.packet(start, 480, discontinuity);
            counters.count_packet(480, discontinuity, fill, jumped);
        };
        packet(0, false);
        packet(10 * HNS_PER_MS, false);
        assert_eq!(counters.glitches(), CaptureGlitches::default());
        // 10 ms late: 480 frames of silence.
        packet(30 * HNS_PER_MS, false);
        // 2 ms late and flagged: 96 more.
        packet(42 * HNS_PER_MS, true);
        // Flagged, on time: a discontinuity with nothing to fill.
        packet(52 * HNS_PER_MS, true);
        assert_eq!(
            counters.glitches(),
            CaptureGlitches {
                discontinuities: 2,
                gap_fill_frames: 576,
                ..CaptureGlitches::default()
            }
        );
        assert_eq!(counters.frames_captured(), 5 * 480);
        // The silence written while nothing comes isn't a glitch.
        assert!(gaps.idle(500 * HNS_PER_MS) > 0);
        assert_eq!(counters.glitches().gap_fill_frames, 576);
    }

    // covers: S229
    #[test]
    fn the_silence_up_to_a_packet_after_a_pause_is_not_counted() {
        let mut gaps = GapFill::new(SESSION_RATE);
        let counters = CaptureCounters::default();
        gaps.packet(0, 480, false);
        // The app pauses: silence up to 40 ms.
        assert_eq!(gaps.idle(50 * HNS_PER_MS), 1_440);
        // It resumes at 60 ms: the 20 ms left get silence, but nothing dropped.
        let (fill, _, jumped) = gaps.packet(60 * HNS_PER_MS, 480, false);
        assert_eq!(fill, 960);
        counters.count_packet(480, false, fill, jumped);
        assert_eq!(counters.glitches(), CaptureGlitches::default());
        // The next packet comes 10 ms late: a real jump, counted.
        let (fill, _, jumped) = gaps.packet(80 * HNS_PER_MS, 480, false);
        counters.count_packet(480, false, fill, jumped);
        assert_eq!(counters.glitches().gap_fill_frames, 480);
    }

    /// `frames` stereo frames of a 1 kHz tone at 48 kHz, which never holds
    /// two zero frames in a row.
    fn tone(frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let v = (i as f32 * 2.0 * std::f32::consts::PI / 48.0 + 0.1).sin() * 0.5;
                [v, v]
            })
            .collect()
    }

    // covers: S229 (zero holes)
    #[test]
    fn a_10_ms_zero_hole_inside_a_tone_is_one_hole() {
        let mut runs = ZeroRuns::new(48_000);
        // A 6 ms hole first: the 10 ms one is the longest.
        runs.observe(&tone(480));
        runs.observe(&[0.0; 288 * 2]);
        runs.observe(&tone(4_800));
        runs.observe(&[0.0; 480 * 2]);
        runs.observe(&tone(4_800));
        assert_eq!(
            runs.holes(),
            ZeroHoles {
                holes: 2,
                frames: 768,
                longest: 480,
                flagged: 0,
            }
        );
    }

    // covers: S229 (zero holes)
    #[test]
    fn long_silence_short_gaps_and_leading_silence_are_no_holes() {
        let mut runs = ZeroRuns::new(48_000);
        // Silence before any sound, then a long pause between two tones.
        runs.observe(&[0.0; 4_800 * 2]);
        runs.observe(&tone(4_800));
        runs.observe_silence(48_000);
        runs.observe(&tone(4_800));
        // 4 ms of zeros is under the 5 ms floor.
        runs.observe(&[0.0; 192 * 2]);
        runs.observe(&tone(480));
        // Trailing silence that never ends in sound.
        runs.observe(&[0.0; 960 * 2]);
        assert_eq!(runs.holes(), ZeroHoles::default());
        let mut silence = ZeroRuns::new(48_000);
        silence.observe(&[0.0; 48_000 * 2]);
        assert_eq!(silence.holes(), ZeroHoles::default());
    }

    // covers: S229 (zero holes)
    #[test]
    fn a_hole_split_across_packets_and_partly_flagged_counts_once_as_flagged() {
        let mut runs = ZeroRuns::new(48_000);
        runs.observe(&tone(480));
        runs.observe(&[0.0; 240 * 2]);
        runs.observe_silence(480);
        runs.observe(&[0.0; 240 * 2]);
        runs.observe(&tone(480));
        // One channel silent while the other plays is sound.
        let mut one_side = tone(480);
        for frame in one_side.chunks_mut(2) {
            frame[0] = 0.0;
        }
        runs.observe(&one_side);
        assert_eq!(
            runs.holes(),
            ZeroHoles {
                holes: 1,
                frames: 960,
                longest: 960,
                flagged: 1,
            }
        );
    }

    // covers: S229 (zero holes)
    #[test]
    fn the_converter_publishes_the_holes_in_what_it_captures() {
        let (_ring, writer) = session_ring();
        let (_control, processor) = equalizer();
        let counters = Arc::new(CaptureCounters::default());
        let mut converter = CaptureConverter::new(
            CAPTURE_ATTEMPTS[0].format,
            writer,
            processor,
            Feeds::default(),
        )
        .unwrap()
        .counting(Arc::clone(&counters));
        // A data hole of 10 ms inside one packet, then a silent packet
        // between two packets of sound.
        let mut packet = tone(1_440);
        packet[480 * 2..960 * 2].fill(0.0);
        converter.push(&f32_bytes(&packet), 1_440, false);
        converter.push(&[], 480, true);
        converter.push(&f32_bytes(&tone(480)), 480, false);
        assert_eq!(
            counters.glitches().zero_holes,
            ZeroHoles {
                holes: 2,
                frames: 960,
                longest: 480,
                flagged: 1,
            }
        );
    }

    // covers: S398
    #[test]
    fn a_packet_inside_the_silence_written_skips_the_frames_filled() {
        let mut gaps = GapFill::new(SESSION_RATE);
        gaps.packet(0, 480, false);
        // Nothing for 50 ms: silence up to 40 ms.
        assert_eq!(gaps.idle(50 * HNS_PER_MS), 1_440);
        // The audio comes back with a packet that started at 35 ms.
        assert_eq!(gaps.packet(35 * HNS_PER_MS, 480, false), (0, 240, false));
        // The next one follows on.
        assert_eq!(gaps.packet(45 * HNS_PER_MS, 480, false), (0, 0, false));
    }

    // covers: S398
    #[test]
    fn late_packets_inside_one_fill_are_never_written_twice() {
        let mut gaps = GapFill::new(SESSION_RATE);
        gaps.packet(0, 480, false);
        // Silence up to 30 ms.
        assert_eq!(gaps.idle(40 * HNS_PER_MS), 960);
        // Two late packets that both lie inside it: neither is written.
        assert_eq!(gaps.packet(10 * HNS_PER_MS, 480, false), (0, 480, false));
        assert_eq!(gaps.packet(20 * HNS_PER_MS, 480, false), (0, 480, false));
        // One that reaches past it is written from its end on.
        assert_eq!(gaps.packet(25 * HNS_PER_MS, 480, false), (0, 240, false));
        assert_eq!(gaps.packet(35 * HNS_PER_MS, 480, false), (0, 0, false));
    }

    // covers: S398
    #[test]
    fn the_first_packet_after_silence_written_before_any_keeps_its_head() {
        // A capture opened at 0 that waited: silence up to 40 ms.
        let mut gaps = GapFill::started(SESSION_RATE, 0);
        assert_eq!(gaps.idle(50 * HNS_PER_MS), 1_920);
        // Its first packet, a song's first 1024 frames, is stamped at 30 ms.
        assert_eq!(gaps.packet(30 * HNS_PER_MS, 1_024, false), (0, 0, false));
        // The next one follows on, and a later pause still fills.
        let next = 30 * HNS_PER_MS + 213_333;
        assert_eq!(gaps.packet(next, 1_024, false), (0, 0, false));
        assert!(gaps.idle(next + 100 * HNS_PER_MS) > 0);
    }

    // covers: S398
    #[test]
    fn an_hour_of_gap_fills_exactly_the_frames_of_an_hour() {
        let mut gaps = GapFill::new(SESSION_RATE);
        gaps.packet(0, 480, false);
        // Wakes about every 10 ms, at uneven times, for an hour.
        let mut written = 0_u64;
        let mut now = 0_u64;
        while now < 3_600_000 * HNS_PER_MS {
            now += 100_003;
            written += gaps.idle(now) as u64;
        }
        // Silence from the packet's end (10 ms) to 10 ms before the last
        // wake, at 48 kHz, to the frame.
        let expected = (now - 20 * HNS_PER_MS) * 48_000 / 10_000_000;
        assert!(
            written.abs_diff(expected) <= 1,
            "{written} frames written, {expected} due"
        );
    }

    // covers: S7
    #[test]
    fn the_airplay_sender_gets_the_equalized_audio_at_44_1_khz() {
        let clock = SenderClock::new(std::time::Instant::now());
        let (_stream, input) =
            Stream::new(StreamConfig::default(), clock, std::time::Instant::now());
        let slot = FeedSlot::new(input);
        let (ring, writer) = session_ring();
        let (_control, processor) = equalizer();
        let lease = slot.lease().expect("the feed is free");
        let feeds = Feeds {
            airplay: Some(lease),
            cast: None,
            calibration: None,
        };
        let mut converter =
            CaptureConverter::new(CAPTURE_ATTEMPTS[0].format, writer, processor, feeds).unwrap();
        // One second at the session rate, in 10 ms packets.
        let packet = f32_bytes(&[0.25; 480 * 2]);
        for _ in 0..100 {
            converter.push(&packet, 480, false);
        }
        assert_eq!(ring.frames_written(), 48_000, "the ring gets it all");
        drop(converter);
        let lease = slot.lease().expect("the capture gave the feed back");
        let position = lease.position();
        assert!((44_000..=44_100).contains(&position), "{position} frames");
    }

    // covers: S281
    #[test]
    fn a_local_output_starts_an_airplay_step_on_the_frame_the_speaker_starts_it() {
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};

        use audiosync_airplay::audio::{FRAMES_PER_PACKET, Frame, read_pcm_payload};
        use audiosync_airplay::rtp::{HEADER_BYTES, RtpHeader};
        use audiosync_airplay::sdp::Codec;
        use audiosync_airplay::session::{MediaDestinations, ReceiverPorts};
        use audiosync_airplay::stream::{PacketKind, SpeakerConfig, StreamEvent};
        use audiosync_core::render::{Renderer, RendererControl};
        use audiosync_core::volume::SharedGain;

        const BLOCK: usize = 480;
        const POLL: f64 = 0.5;
        let start = std::time::Instant::now();
        let clock = SenderClock::new(start);
        let config = StreamConfig {
            latency_frames: 4_410,
            input_frames: 88_200,
            ..StreamConfig::default()
        };
        let (mut stream, input) = Stream::new(config, clock, start);
        let slot = FeedSlot::new(input);
        let (ring, writer) = session_ring();
        let (_control, processor) = equalizer();
        let feeds = Feeds {
            airplay: Some(slot.lease().expect("the feed is free")),
            cast: None,
            calibration: None,
        };
        let mut converter =
            CaptureConverter::new(CAPTURE_ATTEMPTS[0].format, writer, processor, feeds).unwrap();
        // A local output held back by L = 100 ms, in step with the speaker.
        let reader = Reader::new(Arc::clone(&ring), SESSION_RATE);
        reader.control().set_delay_frames(4_800);
        let control = RendererControl::new(&reader);
        let gain = Arc::new(SharedGain::new(1.0));
        let mut renderer =
            Renderer::new(reader, &control, gain, SESSION_RATE, SESSION_RATE, 2).unwrap();
        let destinations = MediaDestinations::new(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 21)), 7000),
            ReceiverPorts {
                server_port: 50_000,
                control_port: 50_001,
                timing_port: 50_002,
            },
        );
        let speaker = stream.add_speaker(
            SpeakerConfig::new(Codec::Pcm, destinations, 0x5EED_1001, 1_007, 1_000_102),
            start,
        );

        let mut step_at = Some(3.2);
        let mut next_poll = POLL;
        let mut blocks = 0u64;
        let mut t = 0.0f64;
        let mut transmits = Vec::new();
        let mut events = Vec::new();
        let mut polled = 0;
        let mut played: Vec<[f32; 2]> = Vec::new();
        let mut step_end = None;
        let mut out = vec![0.0f32; BLOCK * 2];
        while t < 5.0 {
            let block_due = (blocks + 1) as f64 * BLOCK as f64 / f64::from(SESSION_RATE);
            let mut next = block_due.min(next_poll);
            if let Some(at) = stream.poll_timeout() {
                next = next.min(clock.seconds(at));
            }
            if let Some(at) = step_at {
                next = next.min(at);
            }
            t = next.max(t + 1e-6);
            let now = clock.instant(t);
            if t + 1e-9 >= block_due {
                let first = ring.frames_written();
                // The right channel names each ring frame, so a played frame tells
                // which one it was whatever gain it got.
                for i in 0..BLOCK {
                    let frame = first + i as u64;
                    converter.stereo[2 * i] = 0.5;
                    converter.stereo[2 * i + 1] = 0.5 * (frame % 65_536) as f32 / 65_536.0;
                }
                converter.write_stereo(BLOCK, now, &mut -1);
                converter.writer.end_block();
                blocks += 1;
                renderer.render(&mut out);
                played.extend(out.chunks(2).map(|frame| [frame[0], frame[1]]));
            }
            if step_at.is_some_and(|at| at <= t + 1e-9) {
                step_at = None;
                stream.step_up(now);
                step_end = Some(played.len());
            }
            stream.handle_timeout(now);
            while let Some(transmit) = stream.poll_transmit() {
                transmits.push(transmit);
            }
            while let Some(event) = stream.poll_event() {
                events.push(event);
            }
            // The host's poll re-times the output to a new L (S177, S281).
            if t + 1e-9 >= next_poll {
                next_poll += POLL;
                for event in &events[polled..] {
                    if let StreamEvent::Timeline { latency, .. } = event {
                        let frames =
                            latency.as_micros() as i64 * i64::from(SESSION_RATE) / 1_000_000;
                        if control.delay_frames() != frames {
                            control.set_delay_frames(frames);
                        }
                    }
                }
                polled = events.len();
            }
        }
        assert_eq!(stream.latency_frames(), 8_820, "Lf steps");

        // The speaker's step starts with the packet that fades out.
        let (first_packet, first_rtptime) = events
            .iter()
            .find_map(|event| match event {
                StreamEvent::FirstSound {
                    packet, rtptime, ..
                } => Some((*packet, *rtptime)),
                _ => None,
            })
            .expect("the speaker sounds");
        let origin = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::Timeline { origin, .. } => Some(*origin),
                _ => None,
            })
            .next_back()
            .unwrap_or(0);
        let mut frames: [Frame; FRAMES_PER_PACKET] = [[0; 2]; FRAMES_PER_PACKET];
        let faded = transmits
            .iter()
            .filter(|transmit| transmit.speaker == speaker && transmit.kind == PacketKind::Audio)
            .find_map(|transmit| {
                let header = RtpHeader::parse(&transmit.bytes)?;
                read_pcm_payload(&transmit.bytes[HEADER_BYTES..], &mut frames);
                let fades = frames[0][0] != 0 && frames[FRAMES_PER_PACKET - 1] == [0, 0];
                fades.then_some(header.timestamp)
            })
            .expect("a packet fades out for the step");
        let timeline = (first_packet * FRAMES_PER_PACKET as u64) as i64
            + i64::from(faded.wrapping_sub(first_rtptime) as i32);
        let position = timeline + origin;
        let expected = position * i64::from(SESSION_RATE) / 44_100;

        // The local output's step starts with its first frame below full.
        let from = step_end.expect("the step was asked");
        let fade = from
            + played[from..]
                .iter()
                .position(|frame| frame[0] < 0.4999)
                .expect("the output fades for the step");
        let named = (f64::from(played[fade][1] / played[fade][0]) * 65_536.0).round() as i64;
        let near = expected.rem_euclid(65_536);
        let wrap = (named - near + 32_768).rem_euclid(65_536) - 32_768;
        let local = expected + wrap;
        let offset = local - expected;
        let packet = (FRAMES_PER_PACKET as i64 * i64::from(SESSION_RATE) + 44_099) / 44_100;
        eprintln!(
            "local step starts {offset} frames ({:.1} ms) after the speaker's",
            offset as f64 * 1000.0 / f64::from(SESSION_RATE)
        );
        assert!(
            offset.abs() <= packet,
            "the local step starts {offset} frames off the speaker's, more than a packet ({packet})"
        );
        // The poll's re-time finds the move made: no second fade.
        assert_eq!(control.delay_frames(), 9_600, "held back by the new L");
        let silent = fade
            + played[fade..]
                .iter()
                .position(|frame| frame[0] == 0.0)
                .expect("the step pauses");
        let back = silent
            + played[silent..]
                .iter()
                .position(|frame| frame[0] >= 0.4999)
                .expect("the output plays again");
        assert!(
            played[back..].iter().all(|frame| frame[0] >= 0.4999),
            "one fade for the step"
        );
    }
}
