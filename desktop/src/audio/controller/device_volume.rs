//! An output device's own volume and mute (spec S192 to S202): which outputs
//! are followed, their readings, the log lines and the fix.
//!
//! Windows keeps a volume and a mute for every endpoint and applies them
//! after AudioSync's gain, so an output left at 13 % in Windows sounds very
//! quiet whatever AudioSync's slider says. The controller follows the own
//! volume of every output that is on and connected, and of no other: it
//! reads it once when the output is switched on or its device comes back,
//! and again whenever Windows reports a change (the driver's notification
//! only marks the endpoint; the read happens here, on the thread that polls).
//! It lets go of an output switched off, unplugged, or at quit. While
//! Windows audio hangs, an output whose listener, read or fix doesn't answer
//! in time shows no device volume and is tried again some seconds later. The
//! core (`audiosync_core::policy::device_volume`) decides what a reading
//! means and what the fix writes; the only writes are that fix, when the
//! user clicks it, and the remembered level (S472), and the row follows what
//! Windows reports afterwards, never the values written. None of this
//! touches an audio thread, the renderers or AudioSync's own volumes.

use std::collections::BTreeMap;

use audiosync_core::policy::device_volume::{DeviceVolume, decision_change};

use super::{Controller, Driver, STALL_RETRY_POLLS, VolumeChange, label};
use crate::audio::backend::{BackendError, BackendEvent};
use crate::audio::routing::EndpointVolume;

/// The debug log's line for the remembered `level` set on `output`.
pub(super) fn remembered_line(
    output: String,
    level: f64,
    set: &Result<(), BackendError>,
) -> String {
    format!(
        "output {output} device volume set to its remembered {}%: {}",
        (level * 100.0).round(),
        outcome(set)
    )
}

/// The outputs whose own volume is followed, by endpoint ID, each with its
/// last reading.
#[derive(Debug, Default)]
pub(super) struct Followed {
    readings: BTreeMap<String, DeviceVolume>,
    /// The outputs to follow whose listener, read or fix didn't answer in
    /// time ([`BackendError::NotResponding`]: Windows audio hangs), each with
    /// the polls left before the next try ([`STALL_RETRY_POLLS`]). They show
    /// no device volume meanwhile and aren't read, since a read would wait
    /// for Windows audio too.
    stalled: BTreeMap<String, u32>,
    /// Changes reported before a listener was renewed, which would drop them.
    owed: Vec<VolumeChange>,
}

impl Followed {
    /// The last reading of output `id`, or `None` while it isn't followed.
    pub(super) fn reading(&self, id: &str) -> Option<DeviceVolume> {
        self.readings.get(id).copied()
    }

    /// One poll passed: each stalled output's next try comes a poll closer.
    pub(super) fn tick(&mut self) {
        for wait in self.stalled.values_mut() {
            *wait = wait.saturating_sub(1);
        }
    }
}

/// A reading as the core decides on it: both parts, or neither when Windows
/// can't activate or read the endpoint's volume control (S194). Callers deal
/// with a read that didn't answer in time first ([`Controller::stalls`]).
pub(super) fn device_volume(volume: Result<EndpointVolume, BackendError>) -> DeviceVolume {
    volume.map_or(DeviceVolume::UNKNOWN, |volume| DeviceVolume {
        volume: Some(f64::from(volume.level)),
        muted: Some(volume.muted),
    })
}

/// A reading as the log shows it: "13%, muted", or "unknown".
pub(crate) fn describe(reading: DeviceVolume) -> String {
    if reading == DeviceVolume::UNKNOWN {
        return "unknown".to_owned();
    }
    let volume = reading.percent().map_or_else(
        || "volume unknown".to_owned(),
        |percent| format!("{percent}%"),
    );
    let mute = match reading.muted {
        Some(true) => "muted",
        Some(false) => "not muted",
        None => "mute unknown",
    };
    format!("{volume}, {mute}")
}

/// How a write of the fix went, for the log.
pub(super) fn outcome(result: &Result<(), BackendError>) -> String {
    match result {
        Ok(()) => "done".to_owned(),
        Err(error) => format!("failed: {error}"),
    }
}

impl<D: Driver> Controller<D> {
    /// Follows the own volume of every output that is on and connected, and
    /// of the reference output while off (S192, S195): an output newly on, or whose device came
    /// back, is registered with Windows and read once, with a line in the
    /// log (S201); one switched off or gone is let go. Called whenever the
    /// outputs that are on, or the connected ones, may have changed.
    pub(super) fn follow_device_volumes(&mut self) {
        self.put_back_local_volumes();
        // The reference is followed while off too, for its System value
        // only (S192, S197).
        let reference = self.policy.reference();
        let mut wanted: Vec<String> = self
            .present
            .iter()
            .filter(|endpoint| {
                self.policy.settings(&endpoint.id).enabled
                    || self.system_master.follows(&endpoint.id)
                    || reference == Some(endpoint.id.as_str())
            })
            .map(|endpoint| endpoint.id.clone())
            .collect();
        // PipeWire's listing leaves AudioSync's own sink out.
        if let Some(stand_in) = self.system_master.stand_in()
            && !wanted.iter().any(|id| id == stand_in)
        {
            wanted.push(stand_in.to_owned());
        }
        let dropped: Vec<String> = self
            .device_volumes
            .readings
            .keys()
            .filter(|id| !wanted.contains(id))
            .cloned()
            .collect();
        for id in dropped {
            self.driver.unwatch_endpoint_volume(&id);
            self.device_volumes.readings.remove(&id);
        }
        self.device_volumes
            .stalled
            .retain(|id, _| wanted.contains(id));
        for id in wanted {
            if self.device_volumes.readings.contains_key(&id)
                || self
                    .device_volumes
                    .stalled
                    .get(&id)
                    .is_some_and(|wait| *wait > 0)
            {
                continue;
            }
            let retried = self.device_volumes.stalled.contains_key(&id);
            let watched = self.driver.watch_endpoint_volume(&id);
            // A listener that didn't register in time leaves the device
            // unread: the read would wait for Windows audio too.
            let read = if watched == Err(BackendError::NotResponding) {
                Err(BackendError::NotResponding)
            } else {
                self.driver.endpoint_volume(&id)
            };
            if self.stalls(&id, &read) {
                continue;
            }
            self.remember_level(&id, &read);
            let reading = device_volume(read);
            self.log.log(|| {
                // Windows can set both parts whenever it can read them.
                let settable = if reading == DeviceVolume::UNKNOWN {
                    "not settable"
                } else {
                    "settable"
                };
                let followed = match &watched {
                    Ok(()) => String::new(),
                    Err(error) => format!("; its changes aren't followed: {error}"),
                };
                format!(
                    "output {} device volume: {}; volume and mute {settable}{followed}",
                    label(&self.names, &id),
                    describe(reading)
                )
            });
            // Back after a stall, outside any change the user made: the row
            // shows it once told.
            if retried && reading.hint().is_some() {
                self.pending
                    .push(BackendEvent::DeviceVolumeChanged { id: id.clone() });
            }
            self.device_volumes.readings.insert(id, reading);
        }
    }

    /// Remembers the level `read` of output `id` while it plays (S472),
    /// unless it is a headset's in call mode (S512).
    fn remember_level(&mut self, id: &str, read: &Result<EndpointVolume, BackendError>) {
        if let Ok(volume) = read
            && !volume.hands_free
        {
            self.local_volumes.reported(id, f64::from(volume.level));
        }
    }

    /// Reads again each followed output that Windows reported a change for
    /// (S195, S202): both parts, whatever the notification said. A new
    /// reading that changes what the row shows is reported as
    /// [`BackendEvent::DeviceVolumeChanged`]; one whose decision changed
    /// gets a line in the log, others none (S201).
    pub(super) fn read_device_volume_changes(&mut self) {
        let mut changes = std::mem::take(&mut self.device_volumes.owed);
        changes.extend(self.driver.endpoint_volume_changes());
        for VolumeChange { id, own } in changes {
            self.read_device_volume_again(id.clone());
            self.follow_master(&id, own);
        }
    }

    /// Whether `result`, of a call on output `id`'s own volume, is Windows
    /// audio not answering in time: then the output stalls
    /// ([`Controller::stall_device_volume`]). Any other result ends a stall.
    fn stalls<T>(&mut self, id: &str, result: &Result<T, BackendError>) -> bool {
        if !matches!(result, Err(BackendError::NotResponding)) {
            self.device_volumes.stalled.remove(id);
            return false;
        }
        self.stall_device_volume(id);
        true
    }

    /// Windows audio didn't answer in time for output `id`'s own volume: its
    /// listener goes, its row shows no device volume (a hint it showed goes,
    /// [`BackendEvent::DeviceVolumeChanged`]) and it isn't read, and it is
    /// tried again [`STALL_RETRY_POLLS`] polls later. The log says so once
    /// until a try works.
    fn stall_device_volume(&mut self, id: &str) {
        self.driver.unwatch_endpoint_volume(id);
        if let Some(before) = self.device_volumes.readings.remove(id)
            && before.hint().is_some()
        {
            self.pending
                .push(BackendEvent::DeviceVolumeChanged { id: id.to_owned() });
        }
        let first = self
            .device_volumes
            .stalled
            .insert(id.to_owned(), STALL_RETRY_POLLS)
            .is_none();
        if first {
            self.log.log(|| {
                format!(
                    "output {} device volume: Windows audio didn't answer in time; none shown \
                     for now, tried again in about ten seconds",
                    label(&self.names, id)
                )
            });
        }
    }

    /// Registers every followed output's listener again and reads it afresh,
    /// after Windows reported a change of the outputs (S202): a device
    /// unplugged and plugged in again between two listings is listed as
    /// before, but its old listener went with it. One whose listener or read
    /// doesn't answer in time shows no device volume until a later try works.
    pub(super) fn renew_device_volumes(&mut self) {
        let changes = self.driver.endpoint_volume_changes();
        self.device_volumes.owed.extend(changes);
        let followed: Vec<String> = self.device_volumes.readings.keys().cloned().collect();
        for id in followed {
            self.driver.unwatch_endpoint_volume(&id);
            let watched = self.driver.watch_endpoint_volume(&id);
            if self.stalls(&id, &watched) {
                continue;
            }
            if let Err(error) = watched {
                self.log.log(|| {
                    format!(
                        "output {} device volume: its changes aren't followed: {error}",
                        label(&self.names, &id)
                    )
                });
            }
            self.read_device_volume_again(id);
        }
    }

    /// Reads followed output `id` again, both parts: logs a change of its
    /// decision (S201), and reports a change of what its row shows. A read
    /// that doesn't answer in time stalls the output instead.
    fn read_device_volume_again(&mut self, id: String) {
        let Some(before) = self.device_volumes.reading(&id) else {
            return;
        };
        let read = self.driver.endpoint_volume(&id);
        if self.stalls(&id, &read) {
            return;
        }
        self.remember_level(&id, &read);
        let reading = device_volume(read);
        if let Some((from, to)) = decision_change(Some(before.decision()), reading.decision()) {
            self.log.log(|| {
                format!(
                    "output {} device volume: {from} → {to} ({})",
                    label(&self.names, &id),
                    describe(reading)
                )
            });
        }
        self.device_volumes.readings.insert(id.clone(), reading);
        if reading.hint() != before.hint() {
            self.pending.push(BackendEvent::DeviceVolumeChanged { id });
        }
    }

    /// The fix the user clicked under output `id` (S197): reads the device
    /// again, since its volume may have changed after the row last did (a
    /// notification not polled yet, or a listener that couldn't register),
    /// and the fix must never lower it; writes what the core decides for
    /// that reading, once each, and logs what it wrote and how each write
    /// went (S201). The row keeps its reading until Windows reports the
    /// change, so a write the device ignores leaves the hint and the fix
    /// showing. An output that isn't followed, or has nothing to fix,
    /// writes nothing. While Windows audio doesn't answer in time, nothing
    /// more is written, and the output stalls: what the device holds isn't
    /// known until a later read.
    pub(super) fn fix_followed_device_volume(&mut self, id: &str) {
        if self.device_volumes.reading(id).is_none() {
            return;
        }
        let read = self.driver.endpoint_volume(id);
        if let Err(error @ BackendError::NotResponding) = &read {
            self.log.log(|| {
                format!(
                    "output {} device volume fix: nothing written: {error}",
                    label(&self.names, id)
                )
            });
            self.stall_device_volume(id);
            return;
        }
        let fix = device_volume(read).fix();
        if fix.is_empty() {
            return;
        }
        let level = fix
            .volume
            .map(|volume| (volume, self.driver.set_endpoint_level(id, volume as f32)));
        // A level write that didn't answer leaves Windows audio hung: the
        // unmute would only wait and fail too.
        let level_hung = matches!(&level, Some((_, Err(BackendError::NotResponding))));
        let unmuted = (fix.unmute && !level_hung).then(|| self.driver.set_endpoint_mute(id, false));
        self.log.log(|| {
            let mut written = Vec::new();
            if let Some((volume, result)) = &level {
                written.push(format!(
                    "volume set to {}%: {}",
                    (volume * 100.0).round(),
                    outcome(result)
                ));
            }
            if let Some(result) = &unmuted {
                written.push(format!("unmuted: {}", outcome(result)));
            } else if fix.unmute {
                written.push("unmute not tried".to_owned());
            }
            format!(
                "output {} device volume fix: {}",
                label(&self.names, id),
                written.join("; ")
            )
        });
        let hung = |result: Option<&Result<(), BackendError>>| {
            matches!(result, Some(Err(BackendError::NotResponding)))
        };
        if level_hung || hung(unmuted.as_ref()) {
            self.stall_device_volume(id);
        }
    }

    /// Sets the remembered levels that waited for the original sound to leave
    /// their output (S524).
    pub(super) fn set_waiting_levels(&mut self) {
        if self.own_output_plays {
            return;
        }
        let original = self.held_out();
        let ready: Vec<String> = self
            .local_volumes
            .waiting()
            .filter(|id| !original.contains(id) && self.policy.settings(id).enabled)
            .cloned()
            .collect();
        for id in ready {
            let now = self.driver.endpoint_volume(&id);
            if !now.as_ref().is_ok_and(|now| !now.hands_free) {
                continue;
            }
            // A move of the user's not followed yet counts instead.
            self.remember_level(&id, &now);
            let Some(level) = self.local_volumes.take_waiting(&id) else {
                continue;
            };
            let set = self.driver.set_endpoint_level(&id, level as f32);
            if set.is_err() {
                self.local_volumes.refused(&id);
            }
            self.log
                .log(|| remembered_line(label(&self.names, &id), level, &set));
        }
    }

    /// Puts back the found level of each output that stopped playing
    /// through AudioSync (switched off, or no session), once no output is
    /// fading out any more (S472); an output that isn't listed keeps it
    /// until it is, a headset in call mode until its stereo sink is back
    /// (S512), one that doesn't read until it does, and one already at that
    /// level isn't written.
    pub(super) fn put_back_local_volumes(&mut self) {
        if self.leaves_system_outputs {
            return;
        }
        let fading = !self.retiring.is_empty();
        let running = self.session.is_some();
        let stopped: Vec<String> = self
            .local_volumes
            .playing()
            .filter(|id| {
                !(running && self.policy.settings(id).enabled)
                    && self.present.iter().any(|endpoint| endpoint.id == **id)
            })
            .cloned()
            .collect();
        for id in stopped {
            // One that doesn't read may be changing to call mode.
            let Ok(now) = self.driver.endpoint_volume(&id) else {
                continue;
            };
            if now.hands_free {
                continue;
            }
            if fading {
                self.local_volumes.stopping(&id, f64::from(now.level));
                continue;
            }
            let Some(level) = self.local_volumes.switched_off(&id) else {
                continue;
            };
            if (f64::from(now.level) - level).abs() < 0.001 {
                continue;
            }
            let set = self.driver.set_endpoint_level(&id, level as f32);
            self.log.log(|| {
                format!(
                    "output {} device volume put back to {}%: {}",
                    label(&self.names, &id),
                    (level * 100.0).round(),
                    outcome(&set)
                )
            });
        }
    }

    /// At the first listing, before anything plays: the found levels an
    /// unclean quit left go back on the outputs listed now (S472). At a late
    /// read of the settings file, `only_lower` ones do (S525).
    pub(super) fn recover_local_volumes(&mut self, only_lower: bool) {
        if self.leaves_system_outputs {
            return;
        }
        // The default output's volume is the master: what it reads is the user's (S494).
        if self.system_master.system_volume
            && let Some((default, _)) = self.heard_output()
            && self.driver.endpoint_volume(&default).is_ok()
        {
            self.local_volumes.master_takes(&default);
        }
        let left: Vec<String> = self.local_volumes.stored.found.keys().cloned().collect();
        let mut current = BTreeMap::new();
        for id in left {
            if self.present.iter().any(|endpoint| endpoint.id == id)
                && let Ok(volume) = self.driver.endpoint_volume(&id)
                && !volume.hands_free
            {
                current.insert(id, f64::from(volume.level));
            }
        }
        let back = if only_lower {
            self.local_volumes.recover_lower(&current)
        } else {
            self.local_volumes.recover(&current)
        };
        for (id, level) in back {
            let set = self.driver.set_endpoint_level(&id, level as f32);
            self.log.log(|| {
                format!(
                    "output {} device volume put back to {}% after an unclean quit: {}",
                    label(&self.names, &id),
                    (level * 100.0).round(),
                    outcome(&set)
                )
            });
        }
    }

    /// The System slider's write (S197), to an output that is followed only.
    /// The row follows what Windows reports afterwards, as after the fix.
    /// Whether Windows took the write.
    pub(super) fn set_followed_device_level(&mut self, id: &str, level: f64) -> bool {
        let Some(reading) = self.device_volumes.reading(id) else {
            return false;
        };
        // The two are one volume, with the stand-in's slider to move too.
        if self.system_master.drives(id) {
            self.move_master(level * 100.0);
            return true;
        }
        if !level.is_finite() {
            return false;
        }
        let level = level.clamp(0.0, 1.0);
        let result = self.driver.set_endpoint_level(id, level as f32);
        // The level goes first so the unmute never plays the old one; a refused level keeps the mute.
        if result.is_ok() && reading.muted == Some(true) {
            let _ = self.driver.set_endpoint_mute(id, false);
        }
        if result.is_ok() {
            let reads = self.driver.endpoint_volume(id).ok();
            if !reads.is_some_and(|volume| volume.hands_free) {
                self.local_volumes
                    .chosen(id, level, reads.map(|volume| f64::from(volume.level)));
            }
        }
        if let Err(error) = &result {
            self.log.log(|| {
                format!(
                    "output {} System slider: volume set to {}%: failed: {error}",
                    label(&self.names, id),
                    (level * 100.0).round()
                )
            });
        }
        self.stalls(id, &result);
        result.is_ok()
    }

    /// Lets go of every output's own volume: AudioSync quits.
    pub(super) fn stop_following_device_volumes(&mut self) {
        for id in std::mem::take(&mut self.device_volumes.readings).into_keys() {
            self.driver.unwatch_endpoint_volume(&id);
        }
        self.device_volumes.stalled.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use audiosync_core::policy::device_volume::{DeviceVolume, Hint};

    use super::super::STALL_RETRY_POLLS;
    use crate::audio::backend::{AudioBackend, BackendError, BackendEvent, SourceId};
    use crate::audio::local_volume::LocalVolumes;
    use crate::audio::mock::{MockBackend, VolumeWrite};
    use crate::debug_log::{DebugLog, FILE_NAME, TEST_FLUSH, read_messages, test_dir};

    const SPEAKERS: &str = "speakers";
    const HEADPHONES: &str = "headphones";

    /// A stopped mock with two outputs, both on and listed once, as at a
    /// launch.
    fn backend() -> MockBackend {
        let mut backend = MockBackend::empty();
        backend.connect_output(SPEAKERS, "Speakers");
        backend.connect_output(HEADPHONES, "Headphones");
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        backend.set_output_enabled(HEADPHONES, true).unwrap();
        backend.list_outputs().unwrap();
        backend
    }

    /// What the backend shows of output `id`'s device volume.
    fn device_volume(backend: &MockBackend, id: &str) -> Option<DeviceVolume> {
        backend
            .outputs()
            .into_iter()
            .find(|output| output.id == id)
            .and_then(|output| output.device_volume)
    }

    fn hint(backend: &MockBackend, id: &str) -> Option<Hint> {
        device_volume(backend, id).and_then(DeviceVolume::hint)
    }

    fn at(volume: f64, muted: bool) -> Option<DeviceVolume> {
        Some(DeviceVolume {
            volume: Some(volume),
            muted: Some(muted),
        })
    }

    /// The outputs whose device volume changed, by the events.
    fn changed(events: &[BackendEvent]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|event| match event {
                BackendEvent::DeviceVolumeChanged { id } => Some(id.as_str()),
                _ => None,
            })
            .collect()
    }

    // covers: S472
    #[test]
    fn a_switched_on_output_gets_back_the_level_it_last_played_at() {
        let mut backend = backend();
        backend.set_output_level(HEADPHONES, 0.18);
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        // Set to 60 % in Windows while it plays.
        backend.set_output_level(HEADPHONES, 0.6);
        backend.poll();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        backend.poll();
        // At 18 % once it is off, the level it was found at.
        backend.set_output_level(HEADPHONES, 0.18);
        backend.poll();
        backend.set_output_enabled(HEADPHONES, true).unwrap();
        backend.poll();
        let percent = device_volume(&backend, HEADPHONES).and_then(DeviceVolume::percent);
        assert_eq!(
            percent,
            Some(60),
            "the level it last played at is set again"
        );
        assert_eq!(hint(&backend, HEADPHONES), None);
    }

    /// One that started without a level read plays at its own level until
    /// it is switched off, also through a stream reset whose first reopen fails.
    // covers: S472
    #[test]
    fn an_output_started_without_a_level_read_keeps_its_level_through_a_failed_reopen() {
        let mut backend = backend();
        backend.set_output_level(HEADPHONES, 0.18);
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.set_output_level(HEADPHONES, 0.6);
        backend.poll();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        backend.poll();
        backend.hide_output_volume(HEADPHONES);
        backend.set_output_enabled(HEADPHONES, true).unwrap();
        backend.poll();
        backend.set_output_level(HEADPHONES, 0.18);
        backend.poll();
        // Its stream resets, and the first reopen fails.
        backend.end_renderer(HEADPHONES);
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceGone));
        backend.poll();
        backend.fail_output(HEADPHONES, None);
        backend.poll();
        let percent = device_volume(&backend, HEADPHONES).and_then(DeviceVolume::percent);
        assert_eq!(percent, Some(18), "it keeps the level it played at");
    }

    /// A DAC plugged into another port comes back under a new endpoint ID
    /// (S384): the level it last played at follows it.
    // covers: S472
    #[test]
    fn a_moved_output_gets_back_the_level_it_last_played_at() {
        const MOVED: &str = "headphones-port-2";
        let mut backend = backend();
        backend.set_output_level(HEADPHONES, 0.18);
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.set_output_level(HEADPHONES, 0.6);
        backend.poll();
        backend.disconnect_output(HEADPHONES);
        backend.poll();
        backend.connect_output(MOVED, "Headphones");
        backend.set_output_level(MOVED, 0.7);
        backend.poll();
        backend.stop();
        backend.poll();
        backend.move_output_settings(HEADPHONES, MOVED).unwrap();
        // A quit before its first start keeps the level for it.
        let mut relaunched = MockBackend::empty();
        relaunched.set_local_volumes(backend.local_volumes());
        relaunched.connect_output(MOVED, "Headphones");
        relaunched.set_output_level(MOVED, 0.7);
        relaunched.set_output_enabled(MOVED, true).unwrap();
        relaunched.list_outputs().unwrap();
        relaunched.poll();
        relaunched.start(&SourceId::WholeSystem).unwrap();
        relaunched.poll();
        let percent = device_volume(&relaunched, MOVED).and_then(DeviceVolume::percent);
        assert_eq!(percent, Some(60), "after a relaunch too");
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        let percent = device_volume(&backend, MOVED).and_then(DeviceVolume::percent);
        assert_eq!(percent, Some(60), "the level it last played at follows it");
        let owed = backend.local_volumes().found.get(HEADPHONES).copied();
        assert!(
            owed.is_some_and(|level| (level - 0.18).abs() < 0.001),
            "the level owed to the old ID stays owed: {owed:?}"
        );
    }

    /// Started in a call, stopped after it: the call's level never reaches
    /// the headset's stereo sink.
    // covers: S512
    #[test]
    fn a_headset_started_in_a_call_keeps_its_stereo_level_after_it() {
        let mut backend = backend();
        let record = backend.volume_record();
        backend.enter_call_mode(HEADPHONES, 1.0);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.leave_call_mode(HEADPHONES, 0.18);
        backend.poll();
        backend.stop();
        backend.poll();
        assert!(record.writes().is_empty(), "{:?}", record.writes());
        let remembered = backend.local_volumes().remembered;
        assert_eq!(remembered.get(HEADPHONES), Some(&f64::from(0.18_f32)));
    }

    /// Started before a call, stopped in it: the level the stereo sink was
    /// found at waits for that sink, and the call's isn't remembered.
    // covers: S512
    #[test]
    fn a_headset_stopped_in_a_call_gets_its_found_level_back_after_it() {
        let mut backend = backend();
        let record = backend.volume_record();
        backend.set_output_level(HEADPHONES, 0.18);
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_output_level(HEADPHONES, 0.6);
        backend.poll();
        backend.enter_call_mode(HEADPHONES, 0.4);
        backend.poll();
        backend.stop();
        backend.poll();
        assert!(record.writes().is_empty(), "{:?}", record.writes());
        backend.leave_call_mode(HEADPHONES, 0.6);
        backend.poll();
        let back = VolumeWrite::Level {
            id: HEADPHONES.to_owned(),
            level: 0.18,
        };
        assert_eq!(record.writes(), [back]);
        let remembered = backend.local_volumes().remembered;
        assert_eq!(remembered.get(HEADPHONES), Some(&f64::from(0.6_f32)));
    }

    /// Stopped while the headset changes mode, when its volume doesn't read:
    /// the found level waits too.
    // covers: S512
    #[test]
    fn a_found_level_waits_while_the_volume_does_not_read() {
        let mut backend = backend();
        let record = backend.volume_record();
        backend.set_output_level(HEADPHONES, 0.18);
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_output_level(HEADPHONES, 0.6);
        backend.poll();
        backend.hide_output_volume(HEADPHONES);
        backend.stop();
        backend.poll();
        assert!(record.writes().is_empty(), "{:?}", record.writes());
        backend.leave_call_mode(HEADPHONES, 0.6);
        backend.poll();
        let back = VolumeWrite::Level {
            id: HEADPHONES.to_owned(),
            level: 0.18,
        };
        assert_eq!(record.writes(), [back]);
    }

    /// Back at 18 %, the level before the second start: 0.9.4 lets go of the
    /// output at the first stop, read or not (its device_volume.rs:368). It
    /// stayed at 60 %.
    // covers: S472
    #[test]
    fn an_output_started_and_stopped_unread_gets_the_next_starts_level_back() {
        let mut backend = backend();
        backend.hide_output_volume(HEADPHONES);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.stop();
        backend.poll();
        assert!(backend.retiring.is_empty(), "the next start is immediate");
        backend.set_output_level(HEADPHONES, 0.18);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.set_output_level(HEADPHONES, 0.6);
        backend.poll();
        backend.stop();
        backend.poll();
        let percent = device_volume(&backend, HEADPHONES).and_then(DeviceVolume::percent);
        assert_eq!(percent, Some(18));
    }

    /// AudioSync quits during a call: the stereo sink stays at the 60 % it
    /// played at, and the next launch puts back its 18 %. 0.9.4 wrote the
    /// 18 % to the call's sink at the quit (its device_volume.rs:368).
    // covers: S472, S512
    #[test]
    fn a_found_level_that_waits_at_a_quit_goes_back_at_the_next_launch() {
        let mut backend = backend();
        let record = backend.volume_record();
        backend.set_output_level(HEADPHONES, 0.18);
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_output_level(HEADPHONES, 0.6);
        backend.poll();
        backend.enter_call_mode(HEADPHONES, 0.4);
        backend.poll();
        backend.shut_down();
        assert!(record.writes().is_empty(), "{:?}", record.writes());
        let mut relaunched = MockBackend::empty();
        relaunched.set_local_volumes(backend.local_volumes());
        relaunched.connect_output(HEADPHONES, "Headphones");
        relaunched.set_output_level(HEADPHONES, 0.6);
        relaunched.set_output_enabled(HEADPHONES, true).unwrap();
        relaunched.list_outputs().unwrap();
        relaunched.poll();
        let percent = device_volume(&relaunched, HEADPHONES).and_then(DeviceVolume::percent);
        assert_eq!(percent, Some(18));
    }

    /// The found level a crash left isn't written to a headset in a call.
    // covers: S512
    #[test]
    fn a_found_level_a_crash_left_is_not_written_in_a_call() {
        let mut backend = MockBackend::empty();
        backend.connect_output(HEADPHONES, "Headphones");
        backend.enter_call_mode(HEADPHONES, 1.0);
        backend.set_local_volumes(LocalVolumes {
            remembered: [(HEADPHONES.to_owned(), 1.0)].into(),
            found: [(HEADPHONES.to_owned(), 0.18)].into(),
            left: Default::default(),
        });
        let record = backend.volume_record();
        backend.list_outputs().unwrap();
        backend.poll();
        assert!(record.writes().is_empty(), "{:?}", record.writes());
        assert_eq!(backend.local_volumes().found.get(HEADPHONES), Some(&0.18));
    }

    // covers: S475
    #[test]
    fn a_test_copy_writes_no_remembered_level() {
        let mut backend = backend();
        backend.leave_system_outputs();
        let record = backend.volume_record();
        backend.set_output_level(HEADPHONES, 0.18);
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.set_output_level(HEADPHONES, 0.6);
        backend.poll();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        backend.poll();
        backend.set_output_level(HEADPHONES, 0.18);
        backend.poll();
        backend.set_output_enabled(HEADPHONES, true).unwrap();
        backend.poll();
        backend.stop();
        backend.poll();
        assert!(record.writes().is_empty(), "{:?}", record.writes());
    }

    /// A System slider move while the output doesn't play is the user's
    /// choice, and a level changed in Windows since wins (S472).
    // covers: S472
    #[test]
    fn a_level_changed_in_windows_after_an_idle_slider_move_wins() {
        let mut backend = backend();
        backend.set_output_level(HEADPHONES, 0.18);
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.set_output_level(HEADPHONES, 0.6);
        backend.poll();
        backend.stop();
        backend.poll();
        // At 30 % on the System slider while nothing plays, then back at
        // 18 % in Windows, the level it was left at.
        assert!(backend.set_device_volume(HEADPHONES, 0.3));
        backend.poll();
        backend.set_output_level(HEADPHONES, 0.18);
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        let percent = device_volume(&backend, HEADPHONES).and_then(DeviceVolume::percent);
        assert_eq!(percent, Some(18), "the level set in Windows last stays");
    }

    /// After a crash, the found level owed to the output that is the
    /// default at the next launch is dropped for good: its volume is the
    /// master (S494).
    // covers: S472
    #[test]
    fn a_found_level_owed_to_the_default_output_after_a_crash_is_dropped_for_good() {
        let mut backend = MockBackend::empty();
        backend.make_master_the_system_volume();
        backend.connect_output(SPEAKERS, "Speakers");
        backend.connect_output(HEADPHONES, "Headphones");
        backend.set_default_output(HEADPHONES);
        backend.set_output_level(HEADPHONES, 0.6);
        backend.set_output_enabled(HEADPHONES, true).unwrap();
        backend.set_local_volumes(LocalVolumes {
            remembered: [(HEADPHONES.to_owned(), 0.6)].into(),
            found: [(HEADPHONES.to_owned(), 0.18)].into(),
            left: Default::default(),
        });
        backend.list_outputs().unwrap();
        backend.poll();
        let percent = |backend: &MockBackend| {
            device_volume(backend, HEADPHONES).and_then(DeviceVolume::percent)
        };
        assert_eq!(percent(&backend), Some(60), "nothing is written at launch");
        let stored = backend.local_volumes();
        assert_eq!(stored.found.get(HEADPHONES), None);
        assert_eq!(stored.remembered.get(HEADPHONES), Some(&0.6));
        // No longer the default, it still gets nothing put back.
        backend.set_default_output(SPEAKERS);
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.stop();
        backend.poll();
        assert_eq!(percent(&backend), Some(60), "nothing is written later");
    }

    // covers: S472
    #[test]
    fn a_settings_file_read_late_keeps_the_found_level_of_an_output_that_plays() {
        let mut backend = backend();
        backend.set_output_level(HEADPHONES, 0.18);
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_output_level(HEADPHONES, 0.6);
        backend.poll();
        // The file ignored at launch is read now, without this output's levels.
        backend.set_local_volumes(LocalVolumes::default());
        backend.stop();
        backend.poll();
        let percent = device_volume(&backend, HEADPHONES).and_then(DeviceVolume::percent);
        assert_eq!(percent, Some(18), "the level it was found at goes back");
    }

    /// The System slider writes the level of an output that is followed,
    /// only when it moves: a start or a stop writes nothing, and an output
    /// switched off isn't written.
    // covers: S192, S197
    #[test]
    fn the_system_slider_writes_the_level_only_when_it_moves() {
        let mut backend = backend();
        let record = backend.volume_record();
        backend.set_output_level(SPEAKERS, 0.5);
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.stop();
        backend.poll();
        assert!(record.writes().is_empty(), "nothing at a start or a stop");
        backend.set_device_volume(SPEAKERS, 0.4);
        assert_eq!(
            record.writes(),
            [VolumeWrite::Level {
                id: SPEAKERS.to_owned(),
                level: 0.4
            }]
        );
        backend.poll();
        assert_eq!(device_volume(&backend, SPEAKERS), at(0.4_f32.into(), false));
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        assert!(!backend.set_device_volume(HEADPHONES, 0.9));
        assert_eq!(record.writes().len(), 1, "an output that is off");
        backend.refuse_volume_writes(Some(BackendError::System {
            call: "IAudioEndpointVolume::SetMasterVolumeLevelScalar",
            code: 0x8000_4005_u32 as i32,
        }));
        assert!(!backend.set_device_volume(SPEAKERS, 0.6), "a refused write");
    }

    /// The System slider on a muted output sets the level first, then
    /// unmutes it, so the old level never plays on the way.
    // covers: S197
    #[test]
    fn the_system_slider_sets_the_level_of_a_muted_output_before_unmuting_it() {
        let mut backend = backend();
        let record = backend.volume_record();
        backend.set_output_level(SPEAKERS, 0.5);
        backend.mute_output(SPEAKERS, true);
        backend.poll();
        assert!(record.writes().is_empty(), "muting alone writes nothing");
        assert!(backend.set_device_volume(SPEAKERS, 0.4));
        assert_eq!(
            record.writes(),
            [
                VolumeWrite::Level {
                    id: SPEAKERS.to_owned(),
                    level: 0.4
                },
                VolumeWrite::Unmute {
                    id: SPEAKERS.to_owned()
                }
            ]
        );
        backend.poll();
        assert_eq!(device_volume(&backend, SPEAKERS), at(0.4_f32.into(), false));
    }

    /// A System slider level a muted output refuses leaves it muted.
    // covers: S197
    #[test]
    fn a_refused_system_slider_level_keeps_a_muted_output_muted() {
        let mut backend = backend();
        let record = backend.volume_record();
        backend.mute_output(SPEAKERS, true);
        backend.poll();
        backend.refuse_volume_writes(Some(BackendError::NotResponding));
        assert!(!backend.set_device_volume(SPEAKERS, 0.4));
        assert_eq!(
            record.writes(),
            [VolumeWrite::Level {
                id: SPEAKERS.to_owned(),
                level: 0.4
            }]
        );
    }

    /// A System slider write Windows refuses logs one line, as the fix's do.
    // covers: S197, S201
    #[test]
    fn a_refused_system_slider_write_logs_a_line() {
        let dir = test_dir("controller-device-volume-slider-refused");
        let log = DebugLog::new(Some(dir.join(FILE_NAME)));
        let mut backend = MockBackend::empty();
        backend.set_debug_log(log.clone());
        backend.connect_output(SPEAKERS, "Speakers");
        backend.list_outputs().unwrap();
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        backend.poll();
        backend.refuse_volume_writes(Some(BackendError::NotResponding));
        assert!(!backend.set_device_volume(SPEAKERS, 0.6));
        let lines: Vec<String> = logged(&log, &dir)
            .into_iter()
            .filter(|message| message.contains("System slider"))
            .collect();
        assert_eq!(
            lines,
            [
                "output \"Speakers\" (speakers) System slider: volume set to 60%: failed: \
                 Windows audio didn't answer in time."
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S195, S202
    #[test]
    fn an_endpoint_volume_notification_updates_the_row() {
        let mut backend = backend();
        let record = backend.volume_record();
        assert_eq!(
            record.watched(),
            [HEADPHONES, SPEAKERS],
            "one listener for each output that is on"
        );
        assert_eq!(device_volume(&backend, SPEAKERS), at(1.0, false));
        backend.start(&SourceId::WholeSystem).unwrap();
        let gain = backend.playing_params(SPEAKERS).unwrap().gain;
        let own_volume = backend.policy().settings(SPEAKERS).volume;
        backend.poll();

        // Windows turns the speakers down twice before the next poll, which
        // reads them again and says so once.
        backend.set_output_level(SPEAKERS, 0.5);
        backend.set_output_level(SPEAKERS, 0.125);
        assert_eq!(changed(&backend.poll()), [SPEAKERS]);
        assert_eq!(hint(&backend, SPEAKERS), Some(Hint::Low { percent: 13 }));
        assert!(changed(&backend.poll()).is_empty(), "nothing new");
        // A notification that changes nothing the row shows says nothing.
        backend.notify_volume(SPEAKERS);
        assert!(changed(&backend.poll()).is_empty());
        backend.mute_output(SPEAKERS, true);
        assert_eq!(changed(&backend.poll()), [SPEAKERS]);
        assert_eq!(
            hint(&backend, SPEAKERS),
            Some(Hint::MutedAndLow { percent: 13 })
        );
        // The device volume is never AudioSync's own (S192).
        assert_eq!(backend.playing_params(SPEAKERS).unwrap().gain, gain);
        assert_eq!(backend.policy().settings(SPEAKERS).volume, own_volume);

        // Switched off, the output has no listener and shows nothing;
        // switched on again, it is read afresh.
        backend.set_output_enabled(SPEAKERS, false).unwrap();
        assert_eq!(record.watched(), [HEADPHONES]);
        assert_eq!(device_volume(&backend, SPEAKERS), None);
        backend.mute_output(SPEAKERS, false);
        assert!(
            changed(&backend.poll()).is_empty(),
            "not followed while off"
        );
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        assert_eq!(record.watched(), [HEADPHONES, SPEAKERS]);
        assert_eq!(hint(&backend, SPEAKERS), Some(Hint::Low { percent: 13 }));

        // A device that goes away drops its listener; back, it is read
        // afresh.
        backend.disconnect_output(HEADPHONES);
        backend.poll();
        assert_eq!(record.watched(), [SPEAKERS]);
        backend.set_output_level(HEADPHONES, 0.25);
        backend.connect_output(HEADPHONES, "Headphones");
        backend.poll();
        assert_eq!(record.watched(), [HEADPHONES, SPEAKERS]);
        assert_eq!(device_volume(&backend, HEADPHONES), at(0.25, false));

        // Quitting removes every listener.
        drop(backend);
        assert!(record.watched().is_empty());
    }

    // covers: S194, S196
    #[test]
    fn an_endpoint_whose_volume_cannot_be_read_shows_nothing() {
        let mut backend = MockBackend::empty();
        backend.connect_output(SPEAKERS, "Speakers");
        backend.hide_output_volume(SPEAKERS);
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        backend.list_outputs().unwrap();
        let record = backend.volume_record();
        assert_eq!(
            device_volume(&backend, SPEAKERS),
            Some(DeviceVolume::UNKNOWN),
            "both parts unknown"
        );
        assert_eq!(hint(&backend, SPEAKERS), None);
        backend.fix_device_volume(SPEAKERS);
        assert!(record.writes().is_empty(), "nothing to fix");
        // Readable again, the next notification shows it.
        backend.set_output_level(SPEAKERS, 0.125);
        assert_eq!(changed(&backend.poll()), [SPEAKERS]);
        assert_eq!(hint(&backend, SPEAKERS), Some(Hint::Low { percent: 13 }));
        // An output switched on that isn't connected is read once it is.
        backend.set_output_enabled("usb", true).unwrap();
        assert_eq!(record.watched(), [SPEAKERS]);
        assert_eq!(device_volume(&backend, "usb"), None);
    }

    // covers: S197
    #[test]
    fn the_fix_reads_the_device_again_and_never_lowers_a_volume_raised_meanwhile() {
        let mut backend = backend();
        let record = backend.volume_record();
        backend.set_output_level(SPEAKERS, 0.125);
        backend.poll();
        assert_eq!(hint(&backend, SPEAKERS), Some(Hint::Low { percent: 13 }));
        // Raised to 90 % in Windows, and clicked before the next poll.
        backend.set_output_level(SPEAKERS, 0.9);
        backend.fix_device_volume(SPEAKERS);
        assert!(record.writes().is_empty(), "never lowered to 75 %");
        // That read doesn't update the row; Windows' notification does.
        assert_eq!(hint(&backend, SPEAKERS), Some(Hint::Low { percent: 13 }));
        backend.poll();
        assert_eq!(hint(&backend, SPEAKERS), None);
        // Muted meanwhile at a fine volume: only unmuted.
        backend.set_output_level(SPEAKERS, 0.125);
        backend.poll();
        backend.set_output_level(SPEAKERS, 0.5);
        backend.mute_output(SPEAKERS, true);
        backend.fix_device_volume(SPEAKERS);
        assert_eq!(
            record.writes(),
            [VolumeWrite::Unmute {
                id: SPEAKERS.to_owned()
            }]
        );
    }

    // covers: S195, S202
    #[test]
    fn an_output_replugged_between_two_listings_is_followed_again() {
        let mut backend = backend();
        let record = backend.volume_record();
        backend.poll();
        // Unplugged and plugged in again before the next listing: the list
        // looks the same, but the old listener went with the device.
        backend.disconnect_output(SPEAKERS);
        backend.set_output_level(SPEAKERS, 0.25);
        backend.connect_output(SPEAKERS, "Speakers");
        backend.poll();
        assert_eq!(record.watched(), [HEADPHONES, SPEAKERS]);
        assert_eq!(device_volume(&backend, SPEAKERS), at(0.25, false));
        backend.set_output_level(SPEAKERS, 0.125);
        assert_eq!(changed(&backend.poll()), [SPEAKERS]);
        assert_eq!(hint(&backend, SPEAKERS), Some(Hint::Low { percent: 13 }));
    }

    // covers: S195, S202
    #[test]
    fn an_output_replugged_while_the_listing_fails_is_followed_again_at_the_next_listing() {
        let mut backend = backend();
        let record = backend.volume_record();
        backend.poll();
        backend.disconnect_output(SPEAKERS);
        backend.set_output_level(SPEAKERS, 0.25);
        backend.connect_output(SPEAKERS, "Speakers");
        backend.fail_listing(Some(BackendError::System {
            call: "IMMDeviceEnumerator::EnumAudioEndpoints",
            code: -1,
        }));
        backend.poll();
        backend.fail_listing(None);
        backend.poll();
        assert_eq!(record.watched(), [HEADPHONES, SPEAKERS]);
        assert_eq!(device_volume(&backend, SPEAKERS), at(0.25, false));
    }

    // covers: S195, S202
    #[test]
    fn an_output_whose_volume_listener_doesnt_answer_shows_no_device_volume_until_a_later_try() {
        let dir = test_dir("controller-device-volume-stalled");
        let log = DebugLog::new(Some(dir.join(FILE_NAME)));
        let mut backend = MockBackend::empty();
        backend.set_debug_log(log.clone());
        backend.connect_output(SPEAKERS, "Speakers");
        backend.connect_output(HEADPHONES, "Headphones");
        backend.list_outputs().unwrap();
        let record = backend.volume_record();
        // Windows audio hangs: the listener isn't there in time, and the
        // device isn't read, since that would wait for Windows audio too.
        backend.stall_device_volumes(true);
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        assert!(record.watched().is_empty());
        assert!(record.reads().is_empty(), "{:?}", record.reads());
        assert_eq!(device_volume(&backend, SPEAKERS), None, "nothing for now");
        // Not tried at every poll: once Windows audio answers again, the
        // next try comes some seconds after the last.
        poll_times(&mut backend, STALL_RETRY_POLLS);
        backend.stall_device_volumes(false);
        poll_times(&mut backend, STALL_RETRY_POLLS - 1);
        assert!(record.watched().is_empty());
        backend.poll();
        assert_eq!(record.watched(), [SPEAKERS]);
        assert_eq!(device_volume(&backend, SPEAKERS), at(1.0, false));

        // Windows reports a change of the outputs while it hangs again: the
        // listener can't be renewed, so the row shows nothing for now.
        backend.set_output_level(SPEAKERS, 0.125);
        backend.poll();
        assert_eq!(hint(&backend, SPEAKERS), Some(Hint::Low { percent: 13 }));
        backend.stall_device_volumes(true);
        let reads = record.reads().len();
        backend.connect_output("usb", "USB DAC");
        assert_eq!(changed(&backend.poll()), [SPEAKERS]);
        assert_eq!(device_volume(&backend, SPEAKERS), None);
        assert_eq!(record.reads().len(), reads, "not read");
        backend.stall_device_volumes(false);
        poll_times(&mut backend, STALL_RETRY_POLLS);
        assert_eq!(record.watched(), [SPEAKERS]);
        assert_eq!(hint(&backend, SPEAKERS), Some(Hint::Low { percent: 13 }));

        // Said once each time it stops answering, not at every try.
        let stalled: Vec<String> = logged(&log, &dir)
            .into_iter()
            .filter(|message| message.contains("didn't answer"))
            .collect();
        assert_eq!(
            stalled,
            [
                "output \"Speakers\" (speakers) device volume: Windows audio didn't answer in \
                 time; none shown for now, tried again in about ten seconds",
                "output \"Speakers\" (speakers) device volume: Windows audio didn't answer in \
                 time; none shown for now, tried again in about ten seconds",
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The log lines about device volumes that didn't answer in time.
    fn stall_lines(log: &DebugLog, dir: &Path) -> Vec<String> {
        logged(log, dir)
            .into_iter()
            .filter(|message| message.contains("didn't answer"))
            .collect()
    }

    const STALLED: &str = "output \"Speakers\" (speakers) device volume: Windows audio didn't \
                           answer in time; none shown for now, tried again in about ten seconds";

    // covers: S195, S202
    #[test]
    fn a_device_volume_read_that_doesnt_answer_shows_none_until_a_later_try() {
        let dir = test_dir("controller-device-volume-read-stalled");
        let log = DebugLog::new(Some(dir.join(FILE_NAME)));
        let mut backend = MockBackend::empty();
        backend.set_debug_log(log.clone());
        backend.connect_output(SPEAKERS, "Speakers");
        backend.list_outputs().unwrap();
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        let record = backend.volume_record();
        backend.set_output_level(SPEAKERS, 0.125);
        backend.poll();
        assert_eq!(hint(&backend, SPEAKERS), Some(Hint::Low { percent: 13 }));

        // Windows reports a change and then hangs in the read: the row shows
        // no device volume for now rather than one that may be stale, and
        // the device isn't read at every poll.
        backend.stall_device_volumes(true);
        backend.set_output_level(SPEAKERS, 0.5);
        let reads = record.reads().len();
        assert_eq!(changed(&backend.poll()), [SPEAKERS]);
        assert_eq!(device_volume(&backend, SPEAKERS), None);
        assert!(record.watched().is_empty(), "its listener goes too");
        poll_times(&mut backend, STALL_RETRY_POLLS - 1);
        assert_eq!(record.reads().len(), reads + 1, "read once");
        // Windows audio answers again: the next try shows it, and says so.
        backend.stall_device_volumes(false);
        backend.set_output_level(SPEAKERS, 0.125);
        assert_eq!(changed(&backend.poll()), [SPEAKERS]);
        assert_eq!(record.watched(), [SPEAKERS]);
        assert_eq!(hint(&backend, SPEAKERS), Some(Hint::Low { percent: 13 }));
        assert_eq!(stall_lines(&log, &dir), [STALLED]);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S197
    #[test]
    fn a_fix_that_windows_audio_doesnt_answer_shows_no_device_volume_until_a_later_try() {
        let dir = test_dir("controller-device-volume-fix-stalled");
        let log = DebugLog::new(Some(dir.join(FILE_NAME)));
        let mut backend = MockBackend::empty();
        backend.set_debug_log(log.clone());
        backend.connect_output(SPEAKERS, "Speakers");
        backend.list_outputs().unwrap();
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        let record = backend.volume_record();
        backend.set_output_level(SPEAKERS, 0.125);
        backend.poll();

        // Windows audio hangs when the user clicks the fix: the read before
        // the writes doesn't answer, so nothing is written, and the hint and
        // its fix go until Windows audio answers again.
        backend.stall_device_volumes(true);
        backend.fix_device_volume(SPEAKERS);
        assert!(record.writes().is_empty(), "{:?}", record.writes());
        assert_eq!(changed(&backend.poll()), [SPEAKERS]);
        assert_eq!(device_volume(&backend, SPEAKERS), None);
        backend.stall_device_volumes(false);
        poll_times(&mut backend, STALL_RETRY_POLLS);
        assert_eq!(hint(&backend, SPEAKERS), Some(Hint::Low { percent: 13 }));

        // A write that doesn't answer in time leaves the device as it may
        // be: no device volume either until the next try reads it.
        backend.refuse_volume_writes(Some(BackendError::NotResponding));
        backend.fix_device_volume(SPEAKERS);
        assert_eq!(
            record.writes(),
            [VolumeWrite::Level {
                id: SPEAKERS.to_owned(),
                level: 0.75
            }]
        );
        assert_eq!(changed(&backend.poll()), [SPEAKERS]);
        assert_eq!(device_volume(&backend, SPEAKERS), None);
        backend.refuse_volume_writes(None);
        poll_times(&mut backend, STALL_RETRY_POLLS);
        assert_eq!(hint(&backend, SPEAKERS), Some(Hint::Low { percent: 13 }));

        let lines: Vec<String> = logged(&log, &dir)
            .into_iter()
            .filter(|message| message.contains("fix") || message.contains("didn't answer"))
            .collect();
        assert_eq!(
            lines,
            [
                "output \"Speakers\" (speakers) device volume fix: nothing written: Windows \
                 audio didn't answer in time.",
                STALLED,
                "output \"Speakers\" (speakers) device volume fix: volume set to 75%: failed: \
                 Windows audio didn't answer in time.",
                STALLED,
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // A level write that doesn't answer leaves Windows audio hung: the
    // unmute after it isn't tried, and the log says so rather than
    // reporting a failure that never happened.
    #[test]
    fn a_fix_whose_level_write_doesnt_answer_tries_no_unmute() {
        let dir = test_dir("controller-device-volume-fix-no-unmute");
        let log = DebugLog::new(Some(dir.join(FILE_NAME)));
        let mut backend = MockBackend::empty();
        backend.set_debug_log(log.clone());
        backend.connect_output(SPEAKERS, "Speakers");
        backend.list_outputs().unwrap();
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        let record = backend.volume_record();
        backend.set_output_level(SPEAKERS, 0.125);
        backend.mute_output(SPEAKERS, true);
        backend.poll();

        backend.refuse_volume_writes(Some(BackendError::NotResponding));
        backend.fix_device_volume(SPEAKERS);
        assert_eq!(
            record.writes(),
            [VolumeWrite::Level {
                id: SPEAKERS.to_owned(),
                level: 0.75
            }]
        );
        let lines: Vec<String> = logged(&log, &dir)
            .into_iter()
            .filter(|message| message.contains("fix"))
            .collect();
        assert_eq!(
            lines,
            [
                "output \"Speakers\" (speakers) device volume fix: volume set to 75%: failed: \
              Windows audio didn't answer in time.; unmute not tried"
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    fn poll_times(backend: &mut MockBackend, polls: u32) {
        for _ in 0..polls {
            backend.poll();
        }
    }

    fn logged(log: &DebugLog, dir: &Path) -> Vec<String> {
        assert!(log.flush(TEST_FLUSH), "the log is written");
        read_messages(&dir.join(FILE_NAME))
    }

    // covers: S201
    #[test]
    fn a_volume_change_logs_only_when_its_decision_changes() {
        let dir = test_dir("controller-device-volume");
        let log = DebugLog::new(Some(dir.join(FILE_NAME)));
        let mut backend = MockBackend::empty();
        backend.set_debug_log(log.clone());
        backend.connect_output(SPEAKERS, "Speakers");
        backend.connect_output(HEADPHONES, "Headphones");
        backend.set_output_level(SPEAKERS, 0.8);
        backend.hide_output_volume(HEADPHONES);
        backend.list_outputs().unwrap();
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        backend.set_output_enabled(HEADPHONES, true).unwrap();
        // Dragged from 80 % to 30 % (no line), on to 20 % (one) and 15 %
        // (none again).
        for level in [0.5, 0.3, 0.2, 0.15] {
            backend.set_output_level(SPEAKERS, level);
            backend.poll();
        }
        backend.fix_device_volume(SPEAKERS);
        backend.poll();
        backend.mute_output(SPEAKERS, true);
        backend.poll();
        backend.refuse_volume_writes(Some(BackendError::System {
            call: "IAudioEndpointVolume::SetMute",
            code: 0x8007_0005_u32 as i32,
        }));
        backend.fix_device_volume(SPEAKERS);
        backend.poll();
        let messages = logged(&log, &dir);
        let lines: Vec<&str> = messages
            .iter()
            .map(String::as_str)
            .filter(|message| message.contains("device volume"))
            .collect();
        assert_eq!(
            lines,
            [
                "output \"Speakers\" (speakers) device volume: 80%, not muted; \
                 volume and mute settable",
                "output \"Headphones\" (headphones) device volume: unknown; \
                 volume and mute not settable",
                "output \"Speakers\" (speakers) device volume: fine → low (20%, not muted)",
                "output \"Speakers\" (speakers) device volume fix: volume set to 75%: done",
                "output \"Speakers\" (speakers) device volume: low → fine (75%, not muted)",
                "output \"Speakers\" (speakers) device volume: fine → muted (75%, muted)",
                "output \"Speakers\" (speakers) device volume fix: unmuted: failed: \
                 IAudioEndpointVolume::SetMute failed (0x80070005).",
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
