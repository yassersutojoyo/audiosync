//! Moving Windows' default output to a silent endpoint while the whole
//! system streams (S469), so apps play where nobody listens and the user
//! hears only AudioSync's copy, and the fallback when it can't move (S470):
//! then the default output gets no copy, since the original plays there.
//!
//! Only the console and multimedia roles move ([`Role`] has no
//! communications role). A restore record goes to the settings file before
//! the first change, so a crash is put right at the next launch. The
//! decisions run over the [`DefaultEndpoints`] and [`RecordStore`] seams,
//! which tests drive with fakes; no test changes the real default output.

use serde::{Deserialize, Serialize};

use super::backend::OutputKind;
use super::outputs::{form_factor, names_headphones};
use super::silent_output::GUARD;
use std::time::{Duration, Instant};

/// How long a silent endpoint that appears mid-stream waits before the
/// switch takes it: an installer step's VC40 guard runs in another process
/// for [`GUARD`] after it sees the cable, polling each second.
const SETTLE: Duration = GUARD.saturating_add(Duration::from_secs(5));

/// A default-output role AudioSync may move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Console,
    Multimedia,
}

/// The roles in the order they move: the first is put back when the second
/// fails.
pub const ROLES: [Role; 2] = [Role::Console, Role::Multimedia];

/// What a restore needs: each role's default before the switch, and the
/// silent endpoint it moved to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub console: String,
    pub multimedia: String,
    pub silent: String,
    /// The silent endpoint's own volume before the mirror's first write
    /// (S495); none where it couldn't be read and in older files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stand_in: Option<StandInVolume>,
    /// Whether the default before the switch was configured or only in use,
    /// on Linux (S477); none on Windows and in older files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured: Option<bool>,
}

/// An endpoint's own slider position, 0 to 1, and mute.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct StandInVolume {
    pub level: f64,
    pub muted: bool,
}

/// What happens to the silent endpoint's own volume around the move (S495).
pub trait MirrorStart {
    /// The volume the silent endpoint `silent` has now, for the record.
    fn found(&mut self, silent: &str) -> Option<StandInVolume>;
    /// Runs once `record` is written, right before the first role moves.
    fn before_move(&mut self, record: &Record);
    /// Runs right after both roles have moved, so a refused move leaves every
    /// volume alone (S469).
    fn after_move(&mut self, record: &Record);
    /// Runs right before the default goes back to `speaker` while the stream
    /// runs on (S524).
    fn before_return(&mut self, speaker: &str);
}

impl Record {
    fn previous(&self, role: Role) -> &str {
        match role {
            Role::Console => &self.console,
            Role::Multimedia => &self.multimedia,
        }
    }
}

/// An active render endpoint, as the choice of a silent one reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub id: String,
    pub kind: OutputKind,
    /// Whether something records the same device's input side, as with a
    /// loopback cable an app listens to: such an endpoint is taken last.
    pub listened: bool,
    /// Whether a process other than AudioSync has an active session on
    /// another endpoint of its VB-CABLE, as an equalizer that records the
    /// cable does: such an endpoint is never the silent one (S469).
    pub relayed: bool,
    /// The processes recording its VB-CABLE, `None` for one that can't be
    /// read; empty for any other device.
    pub recorders: Vec<Option<u32>>,
    /// Whether it holds Windows' communications role, where a call plays:
    /// such an endpoint is never the silent one (S486).
    pub communications: bool,
    /// Its device is VB-CABLE (`crate::audio::silent_output::is_vb_cable`).
    pub vb_cable: bool,
    /// The channels of its device format, when they could be read.
    pub channels: Option<u16>,
    /// The channels of its driver's default format, when they could be read;
    /// only logged, to tell VB-CABLE's endpoints apart.
    pub oem_channels: Option<u16>,
    /// Its `PKEY_AudioEndpoint_FormFactor`, when it could be read.
    pub form_factor: Option<u32>,
}

/// Windows' default output per role, and the active render endpoints.
pub trait DefaultEndpoints: Send {
    /// The role's default endpoint ID; `None` when no endpoint has the role.
    fn default_id(&mut self, role: Role) -> Result<Option<String>, String>;
    /// Makes `id` the role's default.
    fn set_default(&mut self, id: &str, role: Role) -> Result<(), String>;
    /// Whether the default is configured or only in use, where the system
    /// tells the two apart (PipeWire, S477).
    fn is_configured(&mut self) -> Option<bool> {
        None
    }
    /// AudioSync's own silent endpoint, where it has one (PipeWire, S477).
    fn own(&self) -> Option<&'static str> {
        None
    }
    /// Clears the configured default, so the system picks one by itself.
    fn clear_default(&mut self) -> Result<(), String> {
        Err("there is no configured default to clear".to_owned())
    }
    /// The active render endpoints.
    fn endpoints(&mut self) -> Result<Vec<Candidate>, String>;
    /// Where a call goes once the recorded default left `listed`: the
    /// endpoint holding Windows' communications role (S509).
    fn call_output(&mut self, listed: &[Candidate]) -> Option<String> {
        listed
            .iter()
            .find(|candidate| candidate.communications)
            .map(|candidate| candidate.id.clone())
    }
}

/// Where the restore record lives: the settings file.
pub trait RecordStore: Send {
    fn load(&mut self) -> Result<Option<Record>, String>;
    /// Writes `record`, or deletes the one there with `None`.
    fn save(&mut self, record: Option<&Record>) -> Result<(), String>;
}

#[derive(Clone, Debug, Default, PartialEq)]
enum State {
    /// The whole system isn't streaming.
    #[default]
    Off,
    /// Streaming with the default left alone, since it already is the silent
    /// endpoint held here or there is none.
    NotNeeded(Option<String>),
    Switched(Record),
    /// Streaming without the switch: the default output gets no copy (S470).
    Fallback,
    /// As [`State::Fallback`] for want of a silent endpoint, until one has
    /// been listed for [`SETTLE`] since the time held here (VC36, VC41).
    AwaitsSilent(Option<Instant>),
}

/// The switch's state across a stream, and the record as on disk.
#[derive(Debug, Default)]
pub struct DefaultSwitch {
    state: State,
    on_disk: Option<Record>,
    /// The Console default as the last put-back left it, `None` when it had
    /// been moved before (S486, S487), or the cable a call was sent off (S523).
    left_on: Option<String>,
    /// The last switch that ended and the Console default it ended on: once
    /// that output leaves, the system may take the silent endpoint again.
    ended: Option<(Record, String)>,
    /// AudioSync is installing VB-CABLE, whose endpoints Windows may make
    /// the default until the install sets them back (VC41).
    installing: bool,
    /// A silent endpoint the default has left, and the volume to put back.
    owed: Option<(String, StandInVolume)>,
    /// The launch couldn't read the store, so a record may wait in it.
    unread: bool,
}

/// The silent endpoint among `endpoints`: a virtual one that isn't among
/// the `chosen` outputs and, when it is VB-CABLE's, reads exactly two
/// channels and the Speakers form factor, since the 16-channel input, which
/// can read two channels too, played nothing (VC75); one nobody
/// listens to first, then one of at most two channels, then the smallest ID.
pub(crate) fn silent_endpoint<'a>(endpoints: &'a [Candidate], chosen: &[&str]) -> Option<&'a str> {
    endpoints
        .iter()
        .filter(|candidate| {
            candidate.kind == OutputKind::Virtual
                && !(candidate.vb_cable
                    && (candidate.channels != Some(2)
                        || candidate.form_factor != Some(form_factor::SPEAKERS)))
                && !candidate.communications
                && !candidate.relayed
                && !chosen.contains(&candidate.id.as_str())
        })
        .min_by_key(|candidate| {
            (
                candidate.listened,
                candidate.channels.unwrap_or(2) > 2,
                &candidate.id,
            )
        })
        .map(|candidate| candidate.id.as_str())
}

/// Whether a process other than `own` has an active session on an endpoint
/// of the cable other than `id`; `cable` holds each of the cable's endpoints
/// with the process of each active session, `None` where it can't be read.
#[cfg(any(windows, test))]
pub(crate) fn cable_used_beside(id: &str, cable: &[(String, Vec<Option<u32>>)], own: u32) -> bool {
    cable
        .iter()
        .any(|(other, pids)| other != id && pids.iter().any(|&pid| pid != Some(own)))
}

/// What the choice read of each of `endpoints`, for the switch's log line.
fn described(endpoints: &[Candidate]) -> String {
    endpoints
        .iter()
        .map(|candidate| {
            let read = |channels: Option<u16>| {
                channels.map_or("unreadable".to_owned(), |count| count.to_string())
            };
            format!(
                "{}: vb_cable {}, channels {}, oem channels {}, form factor {}, listened {}, communications {}",
                candidate.id,
                candidate.vb_cable,
                read(candidate.channels),
                read(candidate.oem_channels),
                candidate
                    .form_factor
                    .map_or("unreadable".to_owned(), |form| form.to_string()),
                candidate.listened,
                candidate.communications
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Whether `role`'s default reads back as `id`.
fn moved(endpoints: &mut dyn DefaultEndpoints, id: &str, role: Role) -> Result<(), String> {
    endpoints.set_default(id, role)?;
    match endpoints.default_id(role)? {
        Some(now) if now == id => Ok(()),
        now => Err(format!(
            "the call succeeded but the default reads {}",
            now.as_deref().unwrap_or("none")
        )),
    }
}

/// Clears the configured default; an error when `silent` stays the default,
/// as a session manager that remembers it from before could have it.
fn cleared(endpoints: &mut dyn DefaultEndpoints, silent: &str, role: Role) -> Result<(), String> {
    endpoints.clear_default()?;
    match endpoints.default_id(role)? {
        Some(now) if now == silent => Err(format!("the default still reads {now}")),
        _ => Ok(()),
    }
}

impl DefaultSwitch {
    /// The switch as it is once the default moved as `record` says.
    pub fn moved_by(record: &Record) -> DefaultSwitch {
        DefaultSwitch {
            state: State::Switched(record.clone()),
            on_disk: Some(record.clone()),
            ..DefaultSwitch::default()
        }
    }

    /// The record the settings file holds, for the adapter's own saves.
    pub fn record(&self) -> Option<&Record> {
        self.on_disk.as_ref()
    }

    /// Whether the launch's restore couldn't read the store (S212).
    pub fn unread(&self) -> bool {
        self.unread
    }

    /// Whether the default output gets no copy now (S470).
    pub fn holds_out_default(&self) -> bool {
        matches!(self.state, State::Fallback | State::AwaitsSilent(_))
    }

    /// Whether the switch is in effect.
    pub fn switched(&self) -> bool {
        matches!(self.state, State::Switched(_))
    }

    /// Whether the Console default `now` is another than the one this stream
    /// set or found, so [`Self::check`] has something to say.
    pub fn left(&self, now: Option<&str>) -> bool {
        match &self.state {
            State::Switched(record) => now != Some(record.silent.as_str()),
            State::NotNeeded(found) => now != found.as_deref(),
            _ => false,
        }
    }

    /// The speaker and the silent endpoint while the switch is in effect.
    pub fn pair(&self) -> Option<(&str, &str)> {
        match &self.state {
            State::Switched(record) => Some((&record.console, &record.silent)),
            _ => None,
        }
    }

    /// The speaker [`Self::restore`] gives the default back to, unless
    /// somebody else moved it already (S524).
    pub fn gives_back_to(&self, endpoints: &mut dyn DefaultEndpoints) -> Option<String> {
        let State::Switched(record) = &self.state else {
            return None;
        };
        let now = endpoints.default_id(Role::Console).ok().flatten();
        let listed = endpoints.endpoints().ok();
        goes_back_to(record, Role::Console, listed.as_deref())
            .filter(|_| now.as_ref() == Some(&record.silent))
    }

    /// Takes the silent endpoint whose found volume goes back now (S497).
    pub fn take_owed(&mut self) -> Option<(String, StandInVolume)> {
        self.owed.take()
    }

    /// Ends the wait of a silent endpoint that appeared mid-stream.
    #[cfg(test)]
    pub fn settled(&mut self) {
        if let State::AwaitsSilent(Some(at)) = &mut self.state {
            *at = Instant::now().checked_sub(SETTLE).unwrap_or(*at);
        }
    }

    /// Whether AudioSync is installing VB-CABLE.
    pub fn installing(&self) -> bool {
        self.installing
    }

    /// Leaves VB-CABLE out of [`Self::silent`] while AudioSync installs it.
    pub fn hold_out_cable(&mut self, installing: bool) {
        self.installing = installing;
    }

    /// The silent endpoint as [`silent_endpoint`] picks it, VB-CABLE left
    /// out while AudioSync installs it (VC41).
    pub fn silent(&self, endpoints: &[Candidate], chosen: &[&str]) -> Option<String> {
        let kept: Vec<Candidate> = endpoints
            .iter()
            .filter(|candidate| !(self.installing && candidate.vb_cable))
            .cloned()
            .collect();
        silent_endpoint(&kept, chosen).map(str::to_owned)
    }

    /// After a silent endpoint was added: a stream that holds the default out
    /// engages again at its next check.
    pub fn try_again(&mut self) {
        if self.holds_out_default() {
            self.state = State::Off;
        }
    }

    /// Whether a whole-system stream has been handled since it started.
    pub fn engaged(&self) -> bool {
        self.state != State::Off
    }

    fn save(&mut self, store: &mut dyn RecordStore, record: Option<&Record>) -> Result<(), String> {
        store.save(record)?;
        self.on_disk = record.cloned();
        // What the store held before is gone.
        self.unread = false;
        Ok(())
    }

    /// At launch, or once a store the launch couldn't read reads (S212):
    /// restores what a record on disk says. A stream may run by then.
    pub fn restore_at_launch(
        &mut self,
        endpoints: &mut dyn DefaultEndpoints,
        store: &mut dyn RecordStore,
    ) -> Vec<String> {
        // The record there is this stream's own.
        if self.switched() {
            return Vec::new();
        }
        let loaded = store.load();
        self.unread = loaded.is_err();
        match loaded {
            Ok(None) => {
                // The system may still know the own one from the run before.
                self.ended = endpoints.own().map(|own| {
                    let record = Record {
                        console: String::new(),
                        multimedia: String::new(),
                        silent: own.to_owned(),
                        stand_in: None,
                        configured: None,
                    };
                    (record, String::new())
                });
                Vec::new()
            }
            Ok(Some(record)) => {
                self.on_disk = Some(record.clone());
                let mut lines = vec!["default output: a restore record is on disk".to_owned()];
                // The stream found the default already moved, so the recorded
                // output plays its copy: put back when the stream ends.
                if matches!(self.state, State::NotNeeded(_))
                    && endpoints
                        .default_id(Role::Console)
                        .is_ok_and(|id| id.as_ref() == Some(&record.silent))
                {
                    self.state = State::Switched(record);
                    return lines;
                }
                lines.extend(self.put_back(endpoints, store, &record, false));
                lines
            }
            Err(error) => vec![format!(
                "default output: the restore record couldn't be read: {error}"
            )],
        }
    }

    /// When the whole system starts streaming to the outputs `chosen`.
    pub fn engage(
        &mut self,
        endpoints: &mut dyn DefaultEndpoints,
        store: &mut dyn RecordStore,
        mirror: &mut dyn MirrorStart,
        chosen: &[&str],
    ) -> Vec<String> {
        match self.try_engage(endpoints, store, mirror, chosen) {
            Ok(line) => vec![line],
            Err(mut lines) => {
                if !matches!(self.state, State::AwaitsSilent(_)) {
                    self.state = State::Fallback;
                }
                lines.push(
                    "default output: Windows' default output gets no copy while this stream runs"
                        .to_owned(),
                );
                lines
            }
        }
    }

    fn try_engage(
        &mut self,
        endpoints: &mut dyn DefaultEndpoints,
        store: &mut dyn RecordStore,
        mirror: &mut dyn MirrorStart,
        chosen: &[&str],
    ) -> Result<String, Vec<String>> {
        let not_moved = |why: String| vec![format!("default output: not moved, {why}")];
        let listed = endpoints
            .endpoints()
            .map_err(|error| not_moved(format!("the endpoints couldn't be listed: {error}")))?;
        let candidates = described(&listed);
        let Some(silent) = self.silent(&listed, chosen) else {
            self.state = State::AwaitsSilent(None);
            return Err(not_moved(format!(
                "no silent endpoint (candidates: {candidates})"
            )));
        };
        let mut previous = Vec::new();
        let mut configured = endpoints.is_configured();
        for role in ROLES {
            match endpoints.default_id(role) {
                // A role a failed restore left on the silent endpoint keeps
                // the default the record on disk has for it.
                Ok(Some(id)) => match &self.on_disk {
                    Some(kept) if id == kept.silent => {
                        configured = kept.configured;
                        previous.push(kept.previous(role).to_owned())
                    }
                    _ => previous.push(id),
                },
                Ok(None) => {
                    self.state = State::NotNeeded(None);
                    return Ok(format!("default output: not moved, no {role:?} default"));
                }
                Err(error) => {
                    return Err(not_moved(format!(
                        "the {role:?} default can't be read: {error}"
                    )));
                }
            }
        }
        if previous.iter().all(|id| *id == silent) {
            self.state = State::NotNeeded(Some(silent.clone()));
            return Ok(format!(
                "default output: not moved, it already is the silent endpoint {silent}                  (candidates: {candidates})"
            ));
        }
        // A record a failed restore left has the volume from before AudioSync.
        let stand_in = match &self.on_disk {
            Some(kept) if kept.silent == silent && kept.stand_in.is_some() => kept.stand_in,
            _ => mirror.found(&silent),
        };
        let record = Record {
            multimedia: previous.pop().unwrap_or_default(),
            console: previous.pop().unwrap_or_default(),
            silent,
            stand_in,
            configured,
        };
        self.save(store, Some(&record)).map_err(|error| {
            not_moved(format!("the restore record couldn't be written: {error}"))
        })?;
        mirror.before_move(&record);
        if let Err(error) = moved(endpoints, &record.silent, Role::Console) {
            let mut lines = not_moved(format!("the Console role didn't move: {error}"));
            self.owe(&record);
            lines.extend(self.drop_record(store));
            return Err(lines);
        }
        if let Err(error) = moved(endpoints, &record.silent, Role::Multimedia) {
            let mut lines = not_moved(format!("the Multimedia role didn't move: {error}"));
            lines.extend(self.put_back(endpoints, store, &record, false));
            return Err(lines);
        }
        mirror.after_move(&record);
        let line = format!(
            "default output: moved to the silent endpoint {} for Console and Multimedia (was {} \
             and {}; candidates: {candidates})",
            record.silent, record.console, record.multimedia
        );
        self.state = State::Switched(record);
        Ok(line)
    }

    fn owe(&mut self, record: &Record) {
        self.owed = record
            .stand_in
            .map(|volume| (record.silent.clone(), volume));
    }

    fn drop_record(&mut self, store: &mut dyn RecordStore) -> Option<String> {
        self.save(store, None)
            .err()
            .map(|error| format!("default output: the restore record couldn't be deleted: {error}"))
    }

    /// While switched and streaming: a silent endpoint that went away or
    /// that the user chose as an output, and a default the user moved, end
    /// the switch for the rest of the stream.
    pub fn check(
        &mut self,
        endpoints: &mut dyn DefaultEndpoints,
        store: &mut dyn RecordStore,
        mirror: &mut dyn MirrorStart,
        chosen: &[&str],
    ) -> Vec<String> {
        if let State::AwaitsSilent(seen) = self.state {
            let listed = endpoints
                .endpoints()
                .is_ok_and(|listed| self.silent(&listed, chosen).is_some());
            match seen {
                _ if !listed => self.state = State::AwaitsSilent(None),
                None => self.state = State::AwaitsSilent(Some(Instant::now())),
                Some(at) if at.elapsed() >= SETTLE => {
                    self.state = State::Off;
                    return self.engage(endpoints, store, mirror, chosen);
                }
                Some(_) => {}
            }
            return Vec::new();
        }
        if let State::NotNeeded(found) = &self.state {
            let picked = ROLES.iter().any(|&role| {
                endpoints
                    .default_id(role)
                    .is_ok_and(|id| id.is_some() && id != *found)
            });
            if !picked {
                return Vec::new();
            }
            self.state = State::Fallback;
            return vec![
                "default output: it was changed outside AudioSync; it gets no copy while this \
                 stream runs"
                    .to_owned(),
            ];
        }
        let State::Switched(record) = &self.state else {
            return Vec::new();
        };
        let record = record.clone();
        let Ok(listed) = endpoints.endpoints() else {
            return Vec::new();
        };
        let gone = !listed.iter().any(|candidate| candidate.id == record.silent);
        let (why, every_role, next) = if gone {
            ("the silent endpoint is gone", true, State::Fallback)
        } else if chosen.contains(&record.silent.as_str()) {
            (
                "the silent endpoint was chosen as an output",
                true,
                State::Fallback,
            )
        } else if ROLES.iter().any(|&role| {
            endpoints
                .default_id(role)
                .is_ok_and(|id| id.is_some_and(|id| id != record.silent))
        }) {
            (
                "the default output was changed outside AudioSync",
                false,
                State::Fallback,
            )
        } else if listed
            .iter()
            .any(|candidate| candidate.id == record.silent && candidate.relayed)
        {
            // The next silent endpoint, if any, is taken after the settle.
            (
                "another app uses the silent endpoint's cable",
                false,
                State::AwaitsSilent(None),
            )
        } else {
            return Vec::new();
        };
        let goes_back = (every_role && record.configured.is_none())
            || endpoints
                .default_id(Role::Console)
                .is_ok_and(|id| id.as_ref() == Some(&record.silent));
        if goes_back && let Some(speaker) = goes_back_to(&record, Role::Console, Some(&listed)) {
            mirror.before_return(&speaker);
        }
        self.state = next;
        let mut lines = vec![format!("default output: {why}")];
        lines.extend(self.put_back(endpoints, store, &record, every_role));
        if self.state == State::Fallback {
            lines.push(
                "default output: Windows' default output gets no copy while this stream runs"
                    .to_owned(),
            );
        }
        lines
    }

    /// Ends the switch: at a stop, a source change or a quit, or with
    /// `streaming` when the session is ending while the stream runs on.
    pub fn restore(
        &mut self,
        endpoints: &mut dyn DefaultEndpoints,
        store: &mut dyn RecordStore,
        streaming: bool,
    ) -> Vec<String> {
        let record = match std::mem::take(&mut self.state) {
            State::Switched(record) => Some(record),
            _ => self.fell_back(endpoints),
        };
        if streaming {
            self.state = State::Fallback;
        }
        record.map_or_else(Vec::new, |record| {
            self.put_back(endpoints, store, &record, false)
        })
    }

    /// The last switch's record when the output it ended on has gone, the
    /// system took the silent endpoint again by itself and there is another
    /// output to go to. With that output there, the silent one is the user's
    /// own pick.
    fn fell_back(&self, endpoints: &mut dyn DefaultEndpoints) -> Option<Record> {
        let (record, ended_on) = self.ended.as_ref()?;
        if endpoints.default_id(Role::Console).ok()?? != record.silent {
            return None;
        }
        let listed = endpoints.endpoints().ok()?;
        let there = |id: &str| listed.iter().any(|candidate| candidate.id == id);
        let target = there(&record.console) || reference(&listed).is_some();
        (target && !there(ended_on)).then(|| record.clone())
    }

    /// Where an app left out for a call is pinned (S486, S509, S511): the
    /// recorded default while it is among `listed`, the active endpoints, or
    /// they can't be listed, else the endpoints' call output unless that is
    /// the silent endpoint, else what a restore would take. For a recorded
    /// default nobody hears it is [`heard_instead`], `on` as there.
    pub fn call_target(
        &self,
        endpoints: &mut dyn DefaultEndpoints,
        listed: Option<&[Candidate]>,
        on: &[&str],
    ) -> Option<String> {
        let record = self.record()?;
        let Some(listed) = listed else {
            return Some(record.console.clone());
        };
        if let Some(console) = listed
            .iter()
            .find(|candidate| candidate.id == record.console)
        {
            let instead = heard_instead(listed, on).filter(|_| console.swallows(&[]));
            return Some(instead.unwrap_or(&record.console).to_owned());
        }
        endpoints
            .call_output(listed)
            .filter(|id| *id != record.silent)
            .or_else(|| reference(listed))
    }

    /// Whether the user picked the default `now` since the switch ended, or
    /// ended it with that pick (S486, S487).
    pub fn picked(&self, now: &str) -> bool {
        self.left_on.as_deref() != Some(now)
    }

    /// A call was sent off the default `now` with no switch (S523).
    pub fn sent_off(&mut self, now: String) {
        self.left_on = Some(now);
    }

    /// Sets each role still on the silent endpoint back to its recorded
    /// default (every role with `every_role`), the reference output (else
    /// the smallest real one) standing in for one that is no longer active,
    /// then deletes the record unless a role failed or was left. A default
    /// that was only in use is cleared instead.
    fn put_back(
        &mut self,
        endpoints: &mut dyn DefaultEndpoints,
        store: &mut dyn RecordStore,
        record: &Record,
        every_role: bool,
    ) -> Vec<String> {
        let mut lines = Vec::new();
        let listed = endpoints.endpoints().ok();
        let mut failed = false;
        let mut moved_before = false;
        for role in ROLES {
            // On Linux only the user or AudioSync changes the configured default.
            if !every_role || record.configured.is_some() {
                match endpoints.default_id(role) {
                    Ok(Some(id)) if id == record.silent => {}
                    // Already back, as when putting back the role before it moved this one.
                    Ok(Some(id)) if id == record.previous(role) => {
                        lines.push(format!("default output: {role:?} is back on {id}"));
                        continue;
                    }
                    Ok(_) => {
                        moved_before |= role == Role::Console;
                        lines.push(format!(
                            "default output: {role:?} left as it is, it isn't on the silent \
                             endpoint"
                        ));
                        continue;
                    }
                    Err(error) => {
                        failed = true;
                        lines.push(format!(
                            "default output: the {role:?} default can't be read: {error}"
                        ));
                        continue;
                    }
                }
            }
            if record.configured == Some(false) {
                match cleared(endpoints, &record.silent, role) {
                    Ok(()) => {
                        lines.push(format!(
                            "default output: {role:?} cleared, none was configured before"
                        ));
                        continue;
                    }
                    Err(error) => lines.push(format!(
                        "default output: {role:?} couldn't be cleared: {error}"
                    )),
                }
            }
            let Some(target) = goes_back_to(record, role, listed.as_deref()) else {
                failed = true;
                lines.push(format!(
                    "default output: {role:?} left as it is, {} isn't active and no \
                     other real output is",
                    record.previous(role)
                ));
                continue;
            };
            let previous = record.previous(role);
            // Named before the stand-in, it is used again once it is back. Only Linux
            // tells a default the user picked from one the system took.
            if target != previous && record.configured.unwrap_or(endpoints.own().is_none()) {
                let _ = endpoints.set_default(previous, role);
            }
            match moved(endpoints, &target, role) {
                Ok(()) => lines.push(format!("default output: {role:?} restored to {target}")),
                Err(error) => {
                    failed = true;
                    lines.push(format!(
                        "default output: {role:?} couldn't be restored to {target}: {error}"
                    ));
                }
            }
        }
        let now = endpoints.default_id(Role::Console).ok().flatten();
        let put_back = now.clone().filter(|now| *now != record.silent);
        self.ended = Some(match put_back {
            // The silent endpoint has its own volume back from here on, and a
            // clear would only have the system take it once more.
            Some(now) => {
                let ended = Record {
                    stand_in: None,
                    configured: None,
                    ..record.clone()
                };
                (ended, now)
            }
            // Nothing was put back, so the next poll tries the whole record.
            None => (record.clone(), String::new()),
        });
        self.left_on = now.filter(|_| !moved_before);
        if failed {
            lines.push("default output: the restore record stays for the next launch".to_owned());
        } else {
            self.owe(record);
            lines.extend(self.drop_record(store));
        }
        lines
    }
}

/// The output a restore gives `role`'s default back to: the recorded one while
/// it is active, or the endpoints can't be listed, else [`reference`]'s.
fn goes_back_to(record: &Record, role: Role, listed: Option<&[Candidate]>) -> Option<String> {
    let previous = record.previous(role);
    let active = !previous.is_empty()
        && listed.is_none_or(|listed| listed.iter().any(|candidate| candidate.id == previous));
    if active {
        Some(previous.to_owned())
    } else {
        listed.and_then(reference)
    }
}

/// The output a restore takes for a recorded default no longer active: the
/// smallest built-in one, else the smallest real one, a headphone sink last.
fn reference(listed: &[Candidate]) -> Option<String> {
    let smallest = |kept: &dyn Fn(OutputKind) -> bool| {
        listed
            .iter()
            .filter(|candidate| kept(candidate.kind))
            .map(|candidate| candidate.id.as_str())
            .min_by_key(|id| (names_headphones(id), *id))
            .map(str::to_owned)
    };
    smallest(&|kind| kind == OutputKind::BuiltIn)
        .or_else(|| smallest(&|kind| kind != OutputKind::Virtual))
}

impl Candidate {
    /// Whether nobody hears what `app`, the processes of one app, plays
    /// here: no other process records this cable (S523).
    pub fn swallows(&self, app: &[u32]) -> bool {
        let own = |pid: &Option<u32>| pid.is_some_and(|pid| app.contains(&pid));
        self.vb_cable && self.recorders.iter().all(own)
    }
}

/// Where a call goes whose default output nobody hears: the output the user
/// has for calls, else one of those `on` in AudioSync, a built-in one first,
/// then the smallest ID; never a virtual one (S523).
pub fn heard_instead<'a>(listed: &'a [Candidate], on: &[&str]) -> Option<&'a str> {
    let real = || {
        listed
            .iter()
            .filter(|output| output.kind != OutputKind::Virtual)
    };
    real()
        .find(|output| output.communications)
        .or_else(|| {
            real()
                .filter(|output| on.contains(&output.id.as_str()))
                .min_by_key(|output| (output.kind != OutputKind::BuiltIn, &output.id))
        })
        .map(|output| output.id.as_str())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::audio::test_cells::SyncRefCell;
    use std::sync::Arc;

    pub(crate) const SPEAKERS: &str = "{0.0.0.00000000}.speakers";
    pub(crate) const HEADSET: &str = "{0.0.0.00000000}.headset";
    pub(crate) const CABLE: &str = "{0.0.0.00000000}.cable";
    const MIXER: &str = "{0.0.0.00000000}.mixer";
    const PHONE: &str = "{0.0.0.00000000}.phone";

    /// What happened, in order, across the fake endpoints and store.
    pub(crate) type Calls = Arc<SyncRefCell<Vec<String>>>;

    pub(crate) struct Fake {
        calls: Calls,
        pub(crate) endpoints: Vec<Candidate>,
        pub(crate) console: Option<String>,
        pub(crate) multimedia: Option<String>,
        /// The communications default, which nothing may change.
        communications: String,
        pub(crate) refuse: Option<Role>,
        /// As on Linux with no configured default: the output the system
        /// takes by itself.
        pub(crate) by_itself: Option<String>,
        /// Set calls that report success without moving the default.
        pub(crate) ignored: bool,
        pub(crate) broken: bool,
        /// The endpoints can't be listed.
        unlisted: bool,
        /// How often the endpoints were listed.
        pub(crate) listings: usize,
    }

    impl Fake {
        pub(crate) fn new(calls: &Calls) -> Fake {
            Fake {
                calls: Arc::clone(calls),
                endpoints: vec![
                    candidate(SPEAKERS, OutputKind::BuiltIn),
                    candidate(HEADSET, OutputKind::Usb),
                    Candidate {
                        channels: Some(2),
                        form_factor: Some(form_factor::SPEAKERS),
                        ..candidate(CABLE, OutputKind::Virtual)
                    },
                ],
                console: Some(SPEAKERS.to_owned()),
                multimedia: Some(SPEAKERS.to_owned()),
                communications: HEADSET.to_owned(),
                refuse: None,
                by_itself: None,
                ignored: false,
                broken: false,
                unlisted: false,
                listings: 0,
            }
        }

        fn slot(&mut self, role: Role) -> &mut Option<String> {
            match role {
                Role::Console => &mut self.console,
                Role::Multimedia => &mut self.multimedia,
            }
        }
    }

    impl DefaultEndpoints for Fake {
        fn default_id(&mut self, role: Role) -> Result<Option<String>, String> {
            if self.broken {
                return Err("class not registered".to_owned());
            }
            Ok(self.slot(role).clone())
        }

        fn set_default(&mut self, id: &str, role: Role) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("set {role:?} {id}"));
            if self.broken || self.refuse == Some(role) {
                return Err("E_FAIL".to_owned());
            }
            if !self.ignored {
                *self.slot(role) = Some(id.to_owned());
            }
            Ok(())
        }

        fn is_configured(&mut self) -> Option<bool> {
            self.by_itself.is_some().then_some(false)
        }

        fn clear_default(&mut self) -> Result<(), String> {
            self.console.clone_from(&self.by_itself);
            self.multimedia.clone_from(&self.by_itself);
            Ok(())
        }

        fn endpoints(&mut self) -> Result<Vec<Candidate>, String> {
            self.listings += 1;
            if self.unlisted {
                return Err("no answer".to_owned());
            }
            Ok(self.endpoints.clone())
        }
    }

    pub(crate) struct Store {
        calls: Calls,
        pub(crate) record: Option<Record>,
        pub(crate) fails: bool,
        /// Another program holds the file, so it can't be read.
        pub(crate) held: bool,
    }

    impl Store {
        pub(crate) fn new(calls: &Calls) -> Store {
            Store {
                calls: Arc::clone(calls),
                record: None,
                fails: false,
                held: false,
            }
        }
    }

    impl RecordStore for Store {
        fn load(&mut self) -> Result<Option<Record>, String> {
            if self.held {
                return Err("another program holds it".to_owned());
            }
            Ok(self.record.clone())
        }

        fn save(&mut self, record: Option<&Record>) -> Result<(), String> {
            let what = if record.is_some() { "write" } else { "delete" };
            self.calls.borrow_mut().push(format!("{what} record"));
            if self.fails {
                return Err("access denied".to_owned());
            }
            self.record = record.cloned();
            Ok(())
        }
    }

    /// A stand-in whose volume can't be read.
    struct NoMirror;

    impl MirrorStart for NoMirror {
        fn found(&mut self, _silent: &str) -> Option<StandInVolume> {
            None
        }

        fn before_move(&mut self, _record: &Record) {}

        fn after_move(&mut self, _record: &Record) {}

        fn before_return(&mut self, _speaker: &str) {}
    }

    /// A fake shared with the test once the controller holds it.
    pub(crate) struct Shared<T>(pub(crate) Arc<SyncRefCell<T>>);

    impl<T> Clone for Shared<T> {
        fn clone(&self) -> Self {
            Shared(Arc::clone(&self.0))
        }
    }

    impl<T: DefaultEndpoints> DefaultEndpoints for Shared<T> {
        fn default_id(&mut self, role: Role) -> Result<Option<String>, String> {
            self.0.borrow_mut().default_id(role)
        }

        fn set_default(&mut self, id: &str, role: Role) -> Result<(), String> {
            self.0.borrow_mut().set_default(id, role)
        }

        fn is_configured(&mut self) -> Option<bool> {
            self.0.borrow_mut().is_configured()
        }

        fn own(&self) -> Option<&'static str> {
            self.0.borrow().own()
        }

        fn clear_default(&mut self) -> Result<(), String> {
            self.0.borrow_mut().clear_default()
        }

        fn endpoints(&mut self) -> Result<Vec<Candidate>, String> {
            self.0.borrow_mut().endpoints()
        }
    }

    impl<T: RecordStore> RecordStore for Shared<T> {
        fn load(&mut self) -> Result<Option<Record>, String> {
            self.0.borrow_mut().load()
        }

        fn save(&mut self, record: Option<&Record>) -> Result<(), String> {
            self.0.borrow_mut().save(record)
        }
    }

    fn candidate(id: &str, kind: OutputKind) -> Candidate {
        Candidate {
            id: id.to_owned(),
            kind,
            listened: false,
            relayed: false,
            recorders: Vec::new(),
            communications: false,
            vb_cable: false,
            channels: None,
            oem_channels: None,
            form_factor: None,
        }
    }

    fn world() -> (Calls, Fake, Store) {
        let calls = Calls::default();
        let fake = Fake::new(&calls);
        let store = Store::new(&calls);
        (calls, fake, store)
    }

    fn switched(fake: &mut Fake, store: &mut Store) -> DefaultSwitch {
        let mut switch = DefaultSwitch::default();
        switch.engage(fake, store, &mut NoMirror, &[SPEAKERS]);
        assert!(switch.switched(), "the switch is in effect");
        switch
    }

    fn defaults(fake: &Fake) -> (Option<&str>, Option<&str>) {
        (fake.console.as_deref(), fake.multimedia.as_deref())
    }

    pub(crate) fn the_record() -> Record {
        Record {
            console: SPEAKERS.to_owned(),
            multimedia: SPEAKERS.to_owned(),
            silent: CABLE.to_owned(),
            stand_in: None,
            configured: None,
        }
    }

    // covers: S469
    #[test]
    fn the_record_is_written_before_the_first_switch() {
        let (calls, mut fake, mut store) = world();
        let switch = switched(&mut fake, &mut store);
        assert_eq!(
            *calls.borrow(),
            [
                "write record".to_owned(),
                format!("set Console {CABLE}"),
                format!("set Multimedia {CABLE}"),
            ]
        );
        assert_eq!(store.record, Some(the_record()));
        assert_eq!(switch.record(), Some(&the_record()));
        assert_eq!(defaults(&fake), (Some(CABLE), Some(CABLE)));
        assert!(!switch.holds_out_default());
    }

    // covers: S469, S470
    #[test]
    fn a_record_that_cant_be_written_switches_nothing() {
        let (calls, mut fake, mut store) = world();
        store.fails = true;
        let mut switch = DefaultSwitch::default();
        switch.engage(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS]);
        assert_eq!(*calls.borrow(), ["write record".to_owned()]);
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(SPEAKERS)));
        assert!(switch.holds_out_default());
    }

    // covers: S509
    #[test]
    fn a_call_goes_to_the_communications_output_once_the_original_left() {
        let (_, mut fake, mut store) = world();
        let switch = switched(&mut fake, &mut store);
        let target = |fake: &mut Fake| {
            let listed = fake.endpoints.clone();
            switch.call_target(fake, Some(&listed), &[])
        };
        assert_eq!(target(&mut fake).as_deref(), Some(SPEAKERS));
        fake.endpoints.retain(|endpoint| endpoint.id != SPEAKERS);
        assert_eq!(target(&mut fake).as_deref(), Some(HEADSET));
        fake.endpoints.push(candidate(PHONE, OutputKind::Bluetooth));
        fake.endpoints[2].communications = true;
        assert_eq!(target(&mut fake).as_deref(), Some(PHONE));
        // A role on the silent endpoint names no output for the call.
        fake.endpoints[2].communications = false;
        fake.endpoints[1].communications = true;
        assert_eq!(target(&mut fake).as_deref(), Some(HEADSET));
    }

    // covers: S469
    #[test]
    fn the_communications_role_is_never_touched() {
        let (calls, mut fake, mut store) = world();
        let mut switch = switched(&mut fake, &mut store);
        switch.restore(&mut fake, &mut store, false);
        assert_eq!(fake.communications, HEADSET);
        assert!(
            calls
                .borrow()
                .iter()
                .filter(|call| call.starts_with("set"))
                .all(|call| call.contains("Console") || call.contains("Multimedia"))
        );
    }

    // covers: S469
    #[test]
    fn a_stop_or_quit_restores_both_roles_and_deletes_the_record() {
        let (_, mut fake, mut store) = world();
        let mut switch = switched(&mut fake, &mut store);
        switch.restore(&mut fake, &mut store, false);
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(SPEAKERS)));
        assert_eq!(store.record, None);
        assert_eq!(switch.record(), None);
        assert!(!switch.engaged());
    }

    // covers: S469
    #[test]
    fn the_next_launch_restores_a_record_left_on_disk() {
        let (_, mut fake, mut store) = world();
        fake.console = Some(CABLE.to_owned());
        fake.multimedia = Some(CABLE.to_owned());
        store.record = Some(the_record());
        let mut switch = DefaultSwitch::default();
        switch.restore_at_launch(&mut fake, &mut store);
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(SPEAKERS)));
        assert_eq!(store.record, None);
    }

    const LAPTOP: &str = "alsa_output.laptop";
    const DESK: &str = "alsa_output.desk";
    const HEADPHONES: &str = "bluez_output.headphones";
    const OWN_SINK: &str = "audiosync-silent";

    /// PipeWire's `default` metadata with a session manager that uses the
    /// configured sink while it is there, else the one configured before,
    /// else the one of the highest priority (S477).
    struct Metadata {
        sinks: Vec<(&'static str, u32)>,
        configured: Option<String>,
        /// The sink configured before that the session manager still prefers
        /// with none configured, or with the configured one gone.
        remembered: Option<&'static str>,
        refuses: bool,
    }

    impl Metadata {
        fn new(configured: Option<&str>) -> Metadata {
            Metadata {
                sinks: vec![(LAPTOP, 1000), (DESK, 900), (OWN_SINK, 0)],
                configured: configured.map(str::to_owned),
                remembered: None,
                refuses: false,
            }
        }

        fn has(&self, sink: &str) -> bool {
            self.sinks.iter().any(|(name, _)| *name == sink)
        }

        fn in_use(&self) -> Option<&str> {
            let by_priority = self.sinks.iter().max_by_key(|(_, priority)| *priority);
            [self.configured.as_deref(), self.remembered]
                .into_iter()
                .flatten()
                .find(|name| self.has(name))
                .or(by_priority.map(|(name, _)| *name))
        }

        fn unplug(&mut self, sink: &str) {
            self.sinks.retain(|(name, _)| *name != sink);
        }

        fn write(&mut self, sink: Option<&str>) -> Result<(), String> {
            if self.refuses {
                return Err("PipeWire doesn't answer".to_owned());
            }
            self.configured = sink.map(str::to_owned);
            Ok(())
        }
    }

    impl DefaultEndpoints for Metadata {
        fn default_id(&mut self, _role: Role) -> Result<Option<String>, String> {
            let configured = self.configured.as_deref();
            Ok(configured
                .filter(|name| *name == OWN_SINK || self.has(name))
                .or(self.in_use())
                .map(str::to_owned))
        }

        fn set_default(&mut self, id: &str, _role: Role) -> Result<(), String> {
            let gone = self.configured.clone().filter(|name| !self.has(name));
            let gone = gone.filter(|name| ![name.as_str(), id].contains(&OWN_SINK));
            self.write(Some(id))?;
            if let Some(gone) = gone {
                self.remembered = self
                    .sinks
                    .iter()
                    .map(|(name, _)| *name)
                    .find(|name| *name == id);
                self.write(Some(&gone))?;
            }
            Ok(())
        }

        fn is_configured(&mut self) -> Option<bool> {
            Some(self.configured.is_some())
        }

        fn own(&self) -> Option<&'static str> {
            Some(OWN_SINK)
        }

        fn clear_default(&mut self) -> Result<(), String> {
            self.write(None)
        }

        fn endpoints(&mut self) -> Result<Vec<Candidate>, String> {
            if self.refuses {
                return Err("PipeWire doesn't answer".to_owned());
            }
            let kind = |name: &str| match name {
                OWN_SINK => OutputKind::Virtual,
                _ => OutputKind::BuiltIn,
            };
            let listed = self.sinks.iter();
            Ok(listed
                .map(|(name, _)| candidate(name, kind(name)))
                .collect())
        }
    }

    /// The whole system streams with the own sink as the default.
    fn streaming(metadata: &mut Metadata, store: &mut Store) -> DefaultSwitch {
        let mut switch = DefaultSwitch::default();
        switch.engage(metadata, store, &mut NoMirror, &[LAPTOP]);
        assert_eq!(metadata.in_use(), Some(OWN_SINK));
        switch
    }

    /// Nothing is configured, the laptop's speakers are in use, and
    /// headphones connected now become the default.
    fn assert_left_to_the_session_manager(metadata: &mut Metadata, store: &Store) {
        assert_eq!(metadata.configured, None);
        assert_eq!(store.record, None);
        assert_eq!(metadata.in_use(), Some(LAPTOP));
        metadata.sinks.push((HEADPHONES, 2000));
        assert_eq!(metadata.in_use(), Some(HEADPHONES));
    }

    // covers: S469, S477
    #[test]
    fn a_default_never_configured_is_cleared_at_a_stop_a_quit_and_a_logout() {
        for still_streaming in [false, true] {
            let (mut metadata, mut store) = (Metadata::new(None), Store::new(&Calls::default()));
            let mut switch = streaming(&mut metadata, &mut store);
            switch.restore(&mut metadata, &mut store, still_streaming);
            assert_left_to_the_session_manager(&mut metadata, &store);
        }
    }

    // covers: S469, S477
    #[test]
    fn a_default_never_configured_is_cleared_at_the_launch_after_a_crash() {
        let (mut metadata, mut store) = (Metadata::new(None), Store::new(&Calls::default()));
        drop(streaming(&mut metadata, &mut store));
        assert_eq!(metadata.configured.as_deref(), Some(OWN_SINK));
        DefaultSwitch::default().restore_at_launch(&mut metadata, &mut store);
        assert_left_to_the_session_manager(&mut metadata, &store);
    }

    // covers: S469, S477
    #[test]
    fn a_default_never_configured_is_cleared_when_the_own_sink_goes() {
        let (mut metadata, mut store) = (Metadata::new(None), Store::new(&Calls::default()));
        let mut switch = streaming(&mut metadata, &mut store);
        metadata.unplug(OWN_SINK);
        switch.check(&mut metadata, &mut store, &mut NoMirror, &[LAPTOP]);
        assert_left_to_the_session_manager(&mut metadata, &store);
    }

    // covers: S469, S477
    #[test]
    fn a_stream_after_a_failed_restore_still_clears_a_default_never_configured() {
        let (mut metadata, mut store) = (Metadata::new(None), Store::new(&Calls::default()));
        let mut switch = streaming(&mut metadata, &mut store);
        metadata.refuses = true;
        switch.restore(&mut metadata, &mut store, false);
        assert!(store.record.is_some(), "the record stays");
        metadata.refuses = false;
        switch.engage(&mut metadata, &mut store, &mut NoMirror, &[LAPTOP]);
        switch.restore(&mut metadata, &mut store, false);
        assert_left_to_the_session_manager(&mut metadata, &store);
    }

    // A session manager that goes back to a sink configured before the last
    // one would leave every app on the own sink, where nobody listens.
    // covers: S469, S477
    #[test]
    fn a_clear_that_leaves_the_own_sink_in_use_sets_the_recorded_one() {
        let (mut metadata, mut store) = (Metadata::new(None), Store::new(&Calls::default()));
        let mut switch = streaming(&mut metadata, &mut store);
        metadata.remembered = Some(OWN_SINK);
        switch.restore(&mut metadata, &mut store, false);
        assert_eq!(metadata.in_use(), Some(LAPTOP));
        assert_eq!(store.record, None);
    }

    // covers: S469, S477
    #[test]
    fn a_configured_default_is_set_back() {
        let (mut metadata, mut store) = (Metadata::new(Some(DESK)), Store::new(&Calls::default()));
        let mut switch = streaming(&mut metadata, &mut store);
        switch.restore(&mut metadata, &mut store, false);
        assert_eq!(metadata.configured.as_deref(), Some(DESK));
        assert_eq!(store.record, None);
    }

    // covers: S469, S477
    #[test]
    fn a_sink_picked_while_streaming_stays_the_configured_one() {
        for found in [None, Some(DESK)] {
            // The laptop's is the one in use before, now picked by hand.
            for picked in [LAPTOP, DESK] {
                for own_sink_gone in [false, true] {
                    let mut store = Store::new(&Calls::default());
                    let mut metadata = Metadata::new(found);
                    let mut switch = streaming(&mut metadata, &mut store);
                    metadata.configured = Some(picked.to_owned());
                    if own_sink_gone {
                        metadata.unplug(OWN_SINK);
                    }
                    switch.check(&mut metadata, &mut store, &mut NoMirror, &[LAPTOP]);
                    switch.restore(&mut metadata, &mut store, false);
                    assert_eq!(
                        metadata.configured.as_deref(),
                        Some(picked),
                        "found {found:?}, own sink gone: {own_sink_gone}"
                    );
                    assert_eq!(store.record, None);
                }
            }
        }
    }

    // covers: S469, S477
    #[test]
    fn a_sink_picked_while_streaming_and_pulled_out_leaves_the_computer_heard() {
        for found in [None, Some(LAPTOP)] {
            let (mut metadata, mut store) = (Metadata::new(found), Store::new(&Calls::default()));
            let mut switch = streaming(&mut metadata, &mut store);
            metadata.configured = Some(DESK.to_owned());
            switch.check(&mut metadata, &mut store, &mut NoMirror, &[LAPTOP]);
            metadata.remembered = Some(OWN_SINK);
            metadata.unplug(DESK);
            assert_eq!(metadata.in_use(), Some(OWN_SINK));
            switch.restore(&mut metadata, &mut store, false);
            assert_eq!(metadata.in_use(), Some(LAPTOP), "found {found:?}");
            metadata.sinks.push((DESK, 900));
            assert_eq!(metadata.in_use(), Some(DESK), "plugged in again");
        }
    }

    // covers: S469, S477
    #[test]
    fn a_sink_pulled_out_after_the_stop_leaves_the_computer_heard() {
        for picked in [false, true] {
            let mut metadata = Metadata::new(Some(if picked { LAPTOP } else { DESK }));
            let mut store = Store::new(&Calls::default());
            let mut switch = streaming(&mut metadata, &mut store);
            if picked {
                metadata.configured = Some(DESK.to_owned());
                switch.check(&mut metadata, &mut store, &mut NoMirror, &[LAPTOP]);
            }
            switch.restore(&mut metadata, &mut store, false);
            assert_eq!(metadata.in_use(), Some(DESK));
            metadata.remembered = Some(OWN_SINK);
            metadata.unplug(DESK);
            // The next poll, with nothing streaming.
            switch.restore(&mut metadata, &mut store, false);
            assert_eq!(metadata.in_use(), Some(LAPTOP), "picked: {picked}");
            metadata.sinks.push((DESK, 900));
            assert_eq!(metadata.in_use(), Some(DESK), "plugged in again");
        }
    }

    // covers: S469, S477
    #[test]
    fn a_picked_sink_pulled_out_while_streaming_is_used_again_once_it_is_back() {
        for crashed in [false, true] {
            let mut metadata = Metadata::new(Some(DESK));
            let mut store = Store::new(&Calls::default());
            let mut switch = streaming(&mut metadata, &mut store);
            metadata.unplug(DESK);
            if crashed {
                DefaultSwitch::default().restore_at_launch(&mut metadata, &mut store);
            } else {
                switch.restore(&mut metadata, &mut store, false);
            }
            assert_eq!(metadata.in_use(), Some(LAPTOP));
            metadata.sinks.push((DESK, 900));
            assert_eq!(metadata.in_use(), Some(DESK), "crashed: {crashed}");
        }
    }

    // covers: S469
    #[test]
    fn a_stop_the_system_answers_late_is_made_good_at_the_next_poll() {
        let mut metadata = Metadata::new(Some(DESK));
        let mut store = Store::new(&Calls::default());
        let mut switch = streaming(&mut metadata, &mut store);
        metadata.unplug(DESK);
        metadata.refuses = true;
        switch.restore(&mut metadata, &mut store, false);
        assert_eq!(metadata.in_use(), Some(OWN_SINK));
        metadata.refuses = false;
        switch.restore(&mut metadata, &mut store, false);
        assert_eq!(metadata.in_use(), Some(LAPTOP));
        assert_eq!(store.record, None);

        // On Windows, with the default unreadable too.
        let (_, mut fake, mut store) = world();
        fake.console = Some(HEADSET.to_owned());
        fake.multimedia = Some(HEADSET.to_owned());
        let mut switch = switched(&mut fake, &mut store);
        fake.endpoints.retain(|candidate| candidate.id != HEADSET);
        fake.broken = true;
        switch.restore(&mut fake, &mut store, false);
        fake.broken = false;
        switch.restore(&mut fake, &mut store, false);
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(SPEAKERS)));
        assert_eq!(store.record, None);
    }

    // covers: S469, S477
    #[test]
    fn a_launch_with_the_configured_sink_gone_leaves_the_computer_heard() {
        let mut metadata = Metadata::new(Some(HEADPHONES));
        let mut store = Store::new(&Calls::default());
        metadata.unplug(DESK);
        // From the run before; the own sink is back with this launch.
        metadata.remembered = Some(OWN_SINK);
        let mut switch = DefaultSwitch::default();
        switch.restore_at_launch(&mut metadata, &mut store);
        switch.restore(&mut metadata, &mut store, false);
        assert_eq!(metadata.in_use(), Some(LAPTOP));
        metadata.sinks.push((HEADPHONES, 2000));
        assert_eq!(metadata.in_use(), Some(HEADPHONES));
        // With no real output there is nothing to go back to yet.
        metadata.sinks = vec![(OWN_SINK, 0)];
        metadata.remembered = Some(OWN_SINK);
        switch.restore(&mut metadata, &mut store, false);
        assert_eq!(metadata.in_use(), Some(OWN_SINK));
        metadata.sinks.push((DESK, 900));
        switch.restore(&mut metadata, &mut store, false);
        assert_eq!(metadata.in_use(), Some(DESK));
    }

    // covers: S469, S477
    #[test]
    fn a_record_without_configured_or_in_use_sets_its_sink() {
        let mut metadata = Metadata::new(Some(OWN_SINK));
        let mut store = Store::new(&Calls::default());
        let record =
            format!(r#"{{"console":"{LAPTOP}","multimedia":"{LAPTOP}","silent":"{OWN_SINK}"}}"#);
        store.record = Some(serde_json::from_str(&record).expect("an older version's record"));
        DefaultSwitch::default().restore_at_launch(&mut metadata, &mut store);
        assert_eq!(metadata.configured.as_deref(), Some(LAPTOP));
        assert_eq!(store.record, None);
    }

    // covers: S469
    #[test]
    fn a_role_that_fails_to_restore_keeps_the_record() {
        let (_, mut fake, mut store) = world();
        let mut switch = switched(&mut fake, &mut store);
        fake.refuse = Some(Role::Multimedia);
        switch.restore(&mut fake, &mut store, false);
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(CABLE)));
        assert_eq!(store.record, Some(the_record()));
        assert_eq!(switch.record(), Some(&the_record()));
    }

    // covers: S469
    #[test]
    fn a_record_kept_after_a_failed_restore_is_never_overwritten_with_the_silent_endpoint() {
        let (_, mut fake, mut store) = world();
        let mut switch = switched(&mut fake, &mut store);
        fake.refuse = Some(Role::Multimedia);
        switch.restore(&mut fake, &mut store, false);
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(CABLE)));
        fake.refuse = None;
        switch.engage(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS]);
        assert_eq!(store.record, Some(the_record()));
        switch.restore(&mut fake, &mut store, false);
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(SPEAKERS)));
        assert_eq!(store.record, None);
    }

    // Windows goes back to an output named while it is away once it is there
    // again, and a later pick then stands (runs 51431096825, 51437334398).
    // covers: S469
    #[test]
    fn a_default_pulled_out_while_streaming_is_named_before_the_one_that_stands_in() {
        for picked in [false, true] {
            let (calls, mut fake, mut store) = world();
            fake.console = Some(HEADSET.to_owned());
            fake.multimedia = Some(HEADSET.to_owned());
            let mut switch = switched(&mut fake, &mut store);
            fake.endpoints.retain(|candidate| candidate.id != HEADSET);
            if picked {
                fake.console = Some(SPEAKERS.to_owned());
                fake.multimedia = Some(SPEAKERS.to_owned());
            }
            calls.borrow_mut().clear();
            switch.restore(&mut fake, &mut store, false);
            assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(SPEAKERS)));
            let calls = calls.borrow();
            let set: Vec<&str> = calls
                .iter()
                .filter_map(|call| call.strip_prefix("set Console "))
                .collect();
            let expected: &[&str] = if picked { &[] } else { &[HEADSET, SPEAKERS] };
            assert_eq!(set, expected, "picked meanwhile: {picked}");
        }
    }

    // covers: S469
    #[test]
    fn without_a_reference_a_gone_default_restores_to_another_real_endpoint() {
        let (_, mut fake, mut store) = world();
        fake.console = Some(HEADSET.to_owned());
        fake.multimedia = Some(HEADSET.to_owned());
        let mut switch = switched(&mut fake, &mut store);
        fake.endpoints = vec![
            candidate(CABLE, OutputKind::Virtual),
            candidate(PHONE, OutputKind::Bluetooth),
        ];
        switch.restore(&mut fake, &mut store, false);
        assert_eq!(defaults(&fake), (Some(PHONE), Some(PHONE)));
        assert_eq!(store.record, None);
    }

    // covers: S469
    #[test]
    fn with_no_real_endpoint_left_the_record_stays() {
        let (_, mut fake, mut store) = world();
        let mut switch = switched(&mut fake, &mut store);
        fake.endpoints = vec![candidate(CABLE, OutputKind::Virtual)];
        switch.restore(&mut fake, &mut store, false);
        assert_eq!(store.record, Some(the_record()));
    }

    // covers: S469
    #[test]
    fn a_previous_default_no_longer_active_restores_to_the_reference() {
        let (_, mut fake, mut store) = world();
        fake.console = Some(HEADSET.to_owned());
        fake.multimedia = Some(HEADSET.to_owned());
        let mut switch = switched(&mut fake, &mut store);
        fake.endpoints.retain(|candidate| candidate.id != HEADSET);
        switch.restore(&mut fake, &mut store, false);
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(SPEAKERS)));
    }

    /// A stream that moved the default from `previous`.
    fn switched_from(previous: &str) -> DefaultSwitch {
        DefaultSwitch {
            state: State::Switched(Record {
                console: previous.to_owned(),
                multimedia: previous.to_owned(),
                ..the_record()
            }),
            ..DefaultSwitch::default()
        }
    }

    // covers: S174, S469
    #[test]
    fn a_previous_default_no_longer_active_restores_to_a_cards_speaker_not_its_jack() {
        const CARD_JACK: &str = "alsa_output.pci-0000_00_1f.3.HiFi__Headphones__sink";
        const CARD_SPEAKER: &str = "alsa_output.pci-0000_00_1f.3.HiFi__Speaker__sink";
        // An empty name: no output from before is known.
        for gone in [HEADSET, ""] {
            let (_, mut fake, mut store) = world();
            fake.console = Some(CABLE.to_owned());
            fake.multimedia = Some(CABLE.to_owned());
            fake.endpoints
                .retain(|candidate| candidate.kind == OutputKind::Virtual);
            fake.endpoints
                .extend([CARD_JACK, CARD_SPEAKER].map(|id| candidate(id, OutputKind::BuiltIn)));
            switched_from(gone).restore(&mut fake, &mut store, false);
            let speaker = Some(CARD_SPEAKER);
            assert_eq!(defaults(&fake), (speaker, speaker), "gone: {gone:?}");
        }
    }

    // covers: S469
    #[test]
    fn with_no_name_and_no_list_a_restore_leaves_the_default_as_it_is() {
        let (_, mut fake, mut store) = world();
        fake.console = Some(CABLE.to_owned());
        fake.multimedia = Some(CABLE.to_owned());
        fake.unlisted = true;
        switched_from("").restore(&mut fake, &mut store, false);
        assert_eq!(defaults(&fake), (Some(CABLE), Some(CABLE)));
    }

    // covers: S469, S470
    #[test]
    fn the_users_own_change_wins() {
        let (calls, mut fake, mut store) = world();
        let mut switch = switched(&mut fake, &mut store);
        fake.multimedia = Some(HEADSET.to_owned());
        calls.borrow_mut().clear();
        switch.check(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS]);
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(HEADSET)));
        assert_eq!(
            *calls.borrow(),
            [
                format!("set Console {SPEAKERS}"),
                "delete record".to_owned()
            ]
        );
        assert!(switch.holds_out_default());
        // Not switched back, nor restored over at the stop.
        switch.check(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS]);
        switch.restore(&mut fake, &mut store, false);
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(HEADSET)));
    }

    /// The user picks the headset while the cable is the default, and the
    /// switch ends.
    fn headset_picked(fake: &mut Fake, store: &mut Store) -> DefaultSwitch {
        let mut switch = switched(fake, store);
        fake.console = Some(HEADSET.to_owned());
        fake.multimedia = Some(HEADSET.to_owned());
        switch.check(fake, store, &mut NoMirror, &[SPEAKERS]);
        assert!(switch.holds_out_default());
        switch
    }

    // Windows may take the default from before as an output leaves.
    // covers: S469, S470
    #[test]
    fn the_silent_endpoint_taken_as_the_picked_output_leaves_is_restored_from() {
        for streaming in [false, true] {
            let (_, mut fake, mut store) = world();
            let mut switch = headset_picked(&mut fake, &mut store);
            fake.endpoints.retain(|candidate| candidate.id != HEADSET);
            fake.console = Some(CABLE.to_owned());
            fake.multimedia = Some(CABLE.to_owned());
            switch.restore(&mut fake, &mut store, streaming);
            assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(SPEAKERS)));
        }
    }

    // covers: S469
    #[test]
    fn a_recorded_software_output_is_restored_as_the_picked_one_leaves() {
        let (_, mut fake, mut store) = world();
        let mut switch = headset_picked(&mut fake, &mut store);
        fake.endpoints
            .retain(|candidate| [SPEAKERS, CABLE].contains(&candidate.id.as_str()));
        for candidate in &mut fake.endpoints {
            candidate.kind = OutputKind::Virtual;
        }
        fake.console = Some(CABLE.to_owned());
        fake.multimedia = Some(CABLE.to_owned());
        switch.restore(&mut fake, &mut store, false);
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(SPEAKERS)));
    }

    // covers: S469
    #[test]
    fn the_silent_endpoint_picked_by_the_user_stays() {
        let (_, mut fake, mut store) = world();
        let mut switch = headset_picked(&mut fake, &mut store);
        fake.console = Some(CABLE.to_owned());
        fake.multimedia = Some(CABLE.to_owned());
        switch.restore(&mut fake, &mut store, false);
        assert_eq!(defaults(&fake), (Some(CABLE), Some(CABLE)));
    }

    // covers: S469, S470
    #[test]
    fn a_vanished_silent_endpoint_restores_both_roles() {
        let (_, mut fake, mut store) = world();
        let mut switch = switched(&mut fake, &mut store);
        fake.endpoints.retain(|candidate| candidate.id != CABLE);
        // Windows picked a default of its own in between.
        fake.console = Some(HEADSET.to_owned());
        fake.multimedia = Some(HEADSET.to_owned());
        switch.check(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS]);
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(SPEAKERS)));
        assert_eq!(store.record, None);
        assert!(switch.holds_out_default());
    }

    // covers: S469
    #[test]
    fn a_cable_another_app_starts_using_hands_the_switch_to_the_next_silent_endpoint() {
        let (_, mut fake, mut store) = world();
        fake.endpoints.push(Candidate {
            channels: Some(2),
            form_factor: Some(form_factor::SPEAKERS),
            ..candidate(MIXER, OutputKind::Virtual)
        });
        let mut switch = switched(&mut fake, &mut store);
        assert_eq!(defaults(&fake), (Some(CABLE), Some(CABLE)));
        // An equalizer starts recording the cable.
        for listed in &mut fake.endpoints {
            listed.relayed = listed.id == CABLE;
        }
        switch.check(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS]);
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(SPEAKERS)));
        assert_eq!(store.record, None);
        switch.check(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS]);
        switch.settled();
        switch.check(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS]);
        assert_eq!(defaults(&fake), (Some(MIXER), Some(MIXER)));
    }

    // covers: S469, S470
    #[test]
    fn choosing_the_silent_endpoint_as_an_output_ends_the_switch() {
        let (_, mut fake, mut store) = world();
        let mut switch = switched(&mut fake, &mut store);
        switch.check(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS, CABLE]);
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(SPEAKERS)));
        assert!(switch.holds_out_default());
    }

    // covers: S469, S470
    #[test]
    fn an_interface_that_fails_falls_back_without_a_switch() {
        let (_, mut fake, mut store) = world();
        fake.broken = true;
        let mut switch = DefaultSwitch::default();
        switch.engage(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS]);
        assert!(switch.holds_out_default());
        assert_eq!(store.record, None);
    }

    // covers: S469, S470
    #[test]
    fn a_success_that_doesnt_move_the_default_falls_back() {
        let (_, mut fake, mut store) = world();
        fake.ignored = true;
        let mut switch = DefaultSwitch::default();
        switch.engage(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS]);
        assert!(switch.holds_out_default());
        assert_eq!(store.record, None);
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(SPEAKERS)));
    }

    // covers: S469
    #[test]
    fn a_second_role_that_fails_puts_the_first_back() {
        let (calls, mut fake, mut store) = world();
        fake.refuse = Some(Role::Multimedia);
        let mut switch = DefaultSwitch::default();
        switch.engage(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS]);
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(SPEAKERS)));
        assert_eq!(
            calls.borrow().last().map(String::as_str),
            Some("delete record")
        );
        assert!(switch.holds_out_default());
    }

    // covers: S469, S470
    #[test]
    fn without_a_silent_endpoint_nothing_moves() {
        let (calls, mut fake, mut store) = world();
        let mut switch = DefaultSwitch::default();
        // The only virtual endpoint is an output the user chose.
        switch.engage(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS, CABLE]);
        assert!(calls.borrow().is_empty());
        assert!(switch.holds_out_default());
    }

    // covers: VC41
    #[test]
    fn a_silent_endpoint_appearing_mid_stream_waits_out_the_install_guard() {
        let (_, mut fake, mut store) = world();
        let at = fake
            .endpoints
            .iter()
            .position(|candidate| candidate.id == CABLE)
            .unwrap();
        let cable = fake.endpoints.remove(at);
        let mut switch = DefaultSwitch::default();
        switch.engage(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS]);
        fake.endpoints.push(cable);
        switch.check(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS]);
        switch.check(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS]);
        // The installer's own VC40 guard would set a move now back.
        assert_eq!(defaults(&fake), (Some(SPEAKERS), Some(SPEAKERS)));
        assert!(switch.holds_out_default());
        switch.settled();
        switch.check(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS]);
        assert_eq!(defaults(&fake), (Some(CABLE), Some(CABLE)));
    }

    // covers: S469
    #[test]
    fn a_default_already_silent_is_neither_moved_nor_recorded() {
        let (calls, mut fake, mut store) = world();
        fake.console = Some(CABLE.to_owned());
        fake.multimedia = Some(CABLE.to_owned());
        let mut switch = DefaultSwitch::default();
        switch.engage(&mut fake, &mut store, &mut NoMirror, &[SPEAKERS]);
        assert!(calls.borrow().is_empty());
        assert!(!switch.holds_out_default());
        assert!(!switch.switched());
    }

    // covers: S469
    #[test]
    fn the_silent_endpoint_is_virtual_unlistened_first_then_the_smallest_id() {
        let mut listed = vec![
            candidate(SPEAKERS, OutputKind::BuiltIn),
            candidate(MIXER, OutputKind::Virtual),
            candidate(CABLE, OutputKind::Virtual),
            candidate(PHONE, OutputKind::Bluetooth),
        ];
        assert_eq!(silent_endpoint(&listed, &[]), Some(CABLE));
        listed[2].listened = true;
        assert_eq!(silent_endpoint(&listed, &[]), Some(MIXER));
        assert_eq!(silent_endpoint(&listed, &[MIXER]), Some(CABLE));
        assert_eq!(silent_endpoint(&listed[..1], &[]), None);
    }

    // covers: S469
    #[test]
    fn a_cable_endpoint_another_app_uses_the_cable_beside_is_never_the_silent_one() {
        let mut listed = vec![
            candidate(MIXER, OutputKind::Virtual),
            candidate(CABLE, OutputKind::Virtual),
        ];
        listed[1].relayed = true;
        assert_eq!(silent_endpoint(&listed, &[]), Some(MIXER));
        listed[0].relayed = true;
        assert_eq!(silent_endpoint(&listed, &[]), None);
    }

    // covers: S469
    #[test]
    fn a_cable_counts_as_used_by_another_apps_session_on_another_of_its_endpoints() {
        const OWN: u32 = 400;
        let cable = |pids: Vec<Option<u32>>| {
            vec![
                (CABLE.to_owned(), vec![Some(OWN), Some(7)]),
                ("{0.0.1.00000000}.cable-output".to_owned(), pids),
            ]
        };
        assert!(!cable_used_beside(CABLE, &cable(vec![]), OWN));
        assert!(!cable_used_beside(CABLE, &cable(vec![Some(OWN)]), OWN));
        assert!(cable_used_beside(CABLE, &cable(vec![Some(7)]), OWN));
        assert!(cable_used_beside(CABLE, &cable(vec![None]), OWN));
    }

    // covers: S486
    #[test]
    fn the_communications_endpoint_is_never_the_silent_one() {
        let mut listed = vec![
            candidate(MIXER, OutputKind::Virtual),
            candidate(CABLE, OutputKind::Virtual),
        ];
        listed[1].communications = true;
        assert_eq!(silent_endpoint(&listed, &[]), Some(MIXER));
        listed[0].communications = true;
        assert_eq!(silent_endpoint(&listed, &[]), None);
    }

    // covers: S469, VC75
    #[test]
    fn the_cables_two_channel_input_is_the_silent_one_whatever_its_id() {
        const WIDE: &str = "{0.0.0.00000000}.cable-16";
        const STEREO: &str = "{0.0.0.00000000}.cable-2";
        let mut listed = vec![
            candidate(WIDE, OutputKind::Virtual),
            candidate(STEREO, OutputKind::Virtual),
        ];
        listed[0].channels = Some(16);
        listed[1].channels = Some(2);
        assert_eq!(silent_endpoint(&listed, &[]), Some(STEREO));
        listed[1].channels = None;
        assert_eq!(silent_endpoint(&listed, &[]), Some(STEREO));
    }

    // covers: VC75
    #[test]
    fn the_cables_16_channel_input_is_never_the_silent_one() {
        let mut listed = vec![
            candidate("{0.0.0.00000000}.cable-2", OutputKind::Virtual),
            candidate("{0.0.0.00000000}.cable-16", OutputKind::Virtual),
        ];
        for cable in &mut listed {
            cable.vb_cable = true;
        }
        listed[0].channels = Some(2);
        listed[0].communications = true;
        listed[1].channels = Some(16);
        assert_eq!(silent_endpoint(&listed, &[]), None);
    }

    // covers: VC75
    #[test]
    fn a_cable_endpoint_whose_channels_cant_be_read_is_never_the_silent_one() {
        const STEREO: &str = "{0.0.0.00000000}.cable-2";
        let mut listed = vec![
            candidate("{0.0.0.00000000}.cable-16", OutputKind::Virtual),
            candidate(STEREO, OutputKind::Virtual),
        ];
        for cable in &mut listed {
            cable.vb_cable = true;
        }
        listed[1].channels = Some(2);
        listed[1].form_factor = Some(form_factor::SPEAKERS);
        listed[1].communications = true;
        assert_eq!(silent_endpoint(&listed, &[]), None);
        listed[1].communications = false;
        assert_eq!(silent_endpoint(&listed, &[]), Some(STEREO));
    }

    // covers: VC75
    #[test]
    fn of_the_cables_two_stereo_inputs_only_the_speakers_one_is_silent() {
        const WIDE: &str = "{0.0.0.00000000}.{0-line-level}";
        const STEREO: &str = "{0.0.0.00000000}.{9-speakers}";
        let mut listed = vec![
            candidate(WIDE, OutputKind::Virtual),
            candidate(STEREO, OutputKind::Virtual),
        ];
        for cable in &mut listed {
            cable.vb_cable = true;
            cable.channels = Some(2);
        }
        listed[0].form_factor = Some(form_factor::LINE_LEVEL);
        listed[1].form_factor = Some(form_factor::SPEAKERS);
        assert_eq!(silent_endpoint(&listed, &[]), Some(STEREO));
        listed[1].communications = true;
        assert_eq!(silent_endpoint(&listed, &[]), None);
        listed[1].communications = false;
        listed[1].form_factor = None;
        assert_eq!(silent_endpoint(&listed, &[]), None);
    }
}
