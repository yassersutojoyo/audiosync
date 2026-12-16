//! The master as the default output's system volume (S493 to S507): which
//! output that is, its arrival, the mirror on the silent stand-in, and the
//! gains of the other speakers. The core decides every value.

use audiosync_core::policy::device_volume::DeviceVolume;
use audiosync_core::policy::system_volume::{
    Arrival, Before, Level, Master, MasterModel, Mirror, Notice, Offset, SavedMaster, Settled,
    first_local_row, first_network_row, master_for_gain, model, position_db,
};

use super::device_volume::outcome;
use super::{Controller, Driver, ROUTING_INTERVAL, label};
use crate::audio::backend::{BackendError, BackendEvent};
use crate::audio::default_output::{MirrorStart, Record, Role, StandInVolume};
use crate::audio::system_master::{MasterNotice, MasterSilence, MasterView, StoredMaster};
use std::time::Instant;

/// An output's own volume as the master reads it (S499).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MasterReading {
    pub level: Level,
    pub muted: bool,
    /// The lowest level above position 0, in dB.
    pub lowest_db: f64,
}

/// The default output the user hears.
#[derive(Clone, Debug, PartialEq)]
struct Heard {
    output: String,
    /// The silent endpoint whose slider the system shows in its place.
    stand_in: Option<String>,
    listed: bool,
    streaming: bool,
}

struct Live {
    heard: Heard,
    master: Master,
    mirror: Mirror,
}

/// The master's state in the controller.
pub(super) struct SystemMaster {
    /// None until the first start after the update.
    pub(super) stored: Option<StoredMaster>,
    /// AudioSync's own master, 0 to 100, for an output without a readable
    /// volume (S505).
    pub(super) in_app: f64,
    live: Option<Live>,
    checked: Option<Instant>,
    notice: Option<MasterNotice>,
    /// What the windows were last told: the position and the rest.
    told: Option<(f64, MasterView)>,
}

impl Default for SystemMaster {
    fn default() -> Self {
        SystemMaster {
            stored: Some(StoredMaster::default()),
            in_app: audiosync_core::volume::DEFAULT_MASTER_POSITION,
            live: None,
            checked: None,
            notice: None,
            told: None,
        }
    }
}

impl SystemMaster {
    /// The outputs whose own volume the master follows.
    pub(super) fn follows(&self, id: &str) -> bool {
        self.live.as_ref().is_some_and(|live| {
            live.heard.output == id || live.heard.stand_in.as_deref() == Some(id)
        })
    }

    /// Whether output `id`'s own volume is the master (S493).
    pub(super) fn drives(&self, id: &str) -> bool {
        self.live.as_ref().is_some_and(|live| {
            live.heard.output == id && live.master.model == MasterModel::SystemVolume
        })
    }

    /// Whether the last arrival was of a running stream.
    pub(super) fn streams(&self) -> bool {
        self.live.as_ref().is_some_and(|live| live.heard.streaming)
    }

    pub(super) fn check_soon(&mut self) {
        self.checked = None;
    }
}

/// The mirror's start while the default output is about to move.
pub(super) struct Starting<'a, D: Driver>(pub(super) &'a mut Controller<D>);

impl<D: Driver> MirrorStart for Starting<'_, D> {
    fn found(&mut self, silent: &str) -> Option<StandInVolume> {
        self.0
            .driver
            .endpoint_volume(silent)
            .ok()
            .map(|volume| StandInVolume {
                level: f64::from(volume.level),
                muted: volume.muted,
            })
    }

    fn before_move(&mut self, record: &Record) {
        self.0
            .master_arrives(record.console.clone(), Some(record.silent.clone()), true);
    }
}

impl<D: Driver> Controller<D> {
    /// The default output the user hears, and the stand-in in its place.
    fn heard_output(&mut self) -> Option<(String, Option<String>)> {
        if let Some((speaker, silent)) = self.default_switch.pair() {
            return Some((speaker.to_owned(), Some(silent.to_owned())));
        }
        // Right after the default moved, the listing still has the old one.
        let moved = self
            .default_output
            .as_mut()
            .and_then(|(endpoints, _)| endpoints.default_id(Role::Console).ok().flatten());
        moved
            .or_else(|| {
                self.present
                    .iter()
                    .find(|endpoint| endpoint.is_default)
                    .map(|endpoint| endpoint.id.clone())
            })
            .map(|id| (id, None))
    }

    /// Follows the default output: an arrival when it, its stand-in or the
    /// streaming changed. Runs at each of those and every
    /// [`ROUTING_INTERVAL`].
    pub(super) fn sync_master(&mut self, streaming: bool) {
        if self.leaves_system_outputs {
            return;
        }
        let changed = self
            .system_master
            .live
            .as_ref()
            .is_none_or(|live| live.heard.streaming != streaming);
        let due = self
            .system_master
            .checked
            .is_none_or(|at| at.elapsed() >= ROUTING_INTERVAL);
        if !changed && !due {
            return;
        }
        self.system_master.checked = Some(Instant::now());
        let Some((output, stand_in)) = self.heard_output() else {
            return;
        };
        // A new default the listing doesn't have yet waits for it.
        if stand_in.is_none() && !self.present.iter().any(|endpoint| endpoint.id == output) {
            self.system_master.check_soon();
            return;
        }
        self.master_arrives(output, stand_in, streaming);
    }

    fn master_arrives(&mut self, output: String, stand_in: Option<String>, streaming: bool) {
        let heard = Heard {
            listed: self.present.iter().any(|endpoint| endpoint.id == output),
            output,
            stand_in,
            streaming,
        };
        if self
            .system_master
            .live
            .as_ref()
            .is_some_and(|live| live.heard == heard)
        {
            return;
        }
        let reading = self.read_heard(&heard);
        if !streaming {
            self.master_rests(heard, reading);
            return;
        }
        let settled = reading.and_then(|reading| self.settle(&heard, reading));
        let mirror = Mirror::default();
        let live = match settled {
            Ok(master) => Live {
                heard,
                master,
                mirror,
            },
            Err(error) => {
                self.log.log(|| {
                    format!(
                        "master: the volume of output {} can't be used, so the master is a gain \
                         on every speaker: {error}",
                        label(&self.names, &heard.output)
                    )
                });
                self.gain_master(heard)
            }
        };
        self.system_master.live = Some(live);
        self.start_mirror();
        self.master_moved();
        self.follow_device_volumes();
    }

    /// Reads the output heard. The mirror needs the write too, so it gets
    /// the level it already has (S498).
    fn read_heard(&mut self, heard: &Heard) -> Result<MasterReading, BackendError> {
        if !heard.listed {
            return Err(BackendError::DeviceGone);
        }
        let reading = self.driver.master_reading(&heard.output)?;
        if heard.streaming && heard.stand_in.is_some() {
            self.driver
                .set_endpoint_level(&heard.output, reading.level.position as f32)?;
            return self.driver.master_reading(&heard.output);
        }
        Ok(reading)
    }

    /// Nothing streams: the master only shows the system volume.
    fn master_rests(&mut self, heard: Heard, reading: Result<MasterReading, BackendError>) {
        let state = &mut self.system_master;
        let shown = match (&heard.stand_in, &state.live, &reading) {
            (Some(_), Some(live), _) => live.master,
            (_, _, Ok(reading)) => Master {
                model: MasterModel::SystemVolume,
                level: reading.level,
                offset: Offset::default(),
                muted: reading.muted,
                held: false,
            },
            _ => in_app_master(state.in_app),
        };
        let mirror = state.live.take().map(|live| live.mirror);
        state.live = Some(Live {
            heard,
            master: Master {
                held: false,
                ..shown
            },
            mirror: mirror.unwrap_or_default(),
        });
        self.follow_device_volumes();
        self.tell_master();
    }

    /// Where the output heard comes from, for the core.
    fn came_from(&self, output: &str) -> Before {
        let state = &self.system_master;
        let Some(stored) = &state.stored else {
            return Before::Update {
                master: state.in_app,
            };
        };
        let Some(last) = &stored.output else {
            return Before::FreshInstall;
        };
        let saved = stored.saved();
        if !stored.system_volume {
            return Before::Changed(SavedMaster {
                gain_db: if state.in_app > 0.0 {
                    position_db(state.in_app)
                } else {
                    saved.gain_db
                },
                silent: saved.silent || state.in_app <= 0.0,
                ..saved
            });
        }
        if last == output {
            Before::Same(saved)
        } else {
            Before::Changed(saved)
        }
    }

    /// Output `id`'s row, unless it only ever played the original sound.
    fn row_heard(&mut self, id: &str) -> Option<f64> {
        if !self.policy.has_settings(id) || self.held_out().iter().any(|held| held == id) {
            return None;
        }
        let chosen = self.policy.enabled_ids();
        let switch = &self.default_switch;
        let plays_direct = self.default_output.as_mut().is_some_and(|(endpoints, _)| {
            endpoints
                .endpoints()
                .is_ok_and(|listed| switch.silent(&listed, &chosen).is_none())
        });
        (!plays_direct).then(|| self.policy.settings(id).volume)
    }

    /// The arrival of S502 and S506 on a readable output: the fold's one
    /// write, the row, the offset and the notice.
    fn settle(&mut self, heard: &Heard, found: MasterReading) -> Result<Master, BackendError> {
        let output = &heard.output;
        let before = self.came_from(output);
        let old_number = match before {
            Before::Update { master } => master,
            _ => found.level.position * 100.0,
        };
        let mut stored = self.system_master.stored.clone().unwrap_or_default();
        let folded = stored.folded.contains(output);
        let arrival = Arrival {
            before,
            found: found.level,
            muted: found.muted,
            lowest_db: found.lowest_db,
            folded,
            row: self.row_heard(output),
        };
        let lowered = arrival.lower().and_then(|lower| {
            let written = self.driver.lower_endpoint(output, lower, found.level);
            self.log.log(|| {
                format!(
                    "master: output {} folded from {:.2} dB: {}",
                    label(&self.names, output),
                    found.level.db,
                    match &written {
                        Ok(level) => format!("now {:.2} dB", level.db),
                        Err(error) => format!("failed: {error}"),
                    }
                )
            });
            written.ok()
        });
        let Settled {
            offset,
            held,
            saved,
            row,
            notice,
        } = arrival
            .settle(lowered)
            .ok_or(BackendError::UnsupportedFormat)?;
        let level = lowered.unwrap_or(found.level);
        stored.output = Some(output.clone());
        stored.system_volume = true;
        stored.folded.insert(output.clone());
        stored.keep(saved);
        if !stored.notice_shown {
            let shown = match notice {
                Notice::None => None,
                Notice::LowerNumber => Some(MasterNotice::LowerNumber {
                    before: old_number,
                    now: level.position * 100.0,
                }),
                Notice::Silent if found.muted => Some(MasterNotice::Muted),
                Notice::Silent => Some(MasterNotice::Zero),
            };
            stored.notice_shown = shown.is_some();
            self.system_master.notice = shown;
        }
        self.system_master.stored = Some(stored);
        if let Some(row) = row
            && self.policy.settings(output).volume != row
        {
            self.policy.set_volume(output, row);
            self.log.log(|| {
                format!(
                    "master: output {} is at {row} in AudioSync now",
                    label(&self.names, output)
                )
            });
        }
        // Nothing is written to it when it stops (S494, S497).
        self.local_volumes.master_takes(output);
        Ok(Master {
            model: MasterModel::SystemVolume,
            level,
            offset,
            muted: found.muted,
            held,
        })
    }

    /// S505: the master as a gain on every speaker, on the stand-in's slider
    /// or AudioSync's own.
    fn gain_master(&mut self, heard: Heard) -> Live {
        let before = self.came_from(&heard.output);
        let state = &mut self.system_master;
        let was_system = state
            .stored
            .as_ref()
            .is_some_and(|stored| stored.system_volume && stored.output.is_some());
        let mut held = false;
        if let Before::Same(saved) | Before::Changed(saved) = before {
            held = saved.silent && (was_system || state.in_app > 0.0);
            if was_system {
                state.in_app = master_for_gain(saved.gain_db);
            }
        }
        let position = state.in_app / 100.0;
        let mut stored = state.stored.take().unwrap_or_default();
        stored.output = Some(heard.output.clone());
        stored.system_volume = false;
        state.stored = Some(stored);
        let mut mirror = Mirror::default();
        let stands_in = heard.stand_in.as_deref().is_some_and(|stand_in| {
            self.driver.endpoint_volume(stand_in).is_ok()
                && self.write_stand_in(&mut mirror, stand_in, position, false)
        });
        Live {
            heard,
            master: Master {
                model: model(false, stands_in),
                level: Level {
                    position,
                    db: position_db(position * 100.0),
                },
                offset: Offset::default(),
                muted: false,
                held,
            },
            mirror,
        }
    }

    /// Puts the speaker's position and mute on the stand-in (S495).
    fn start_mirror(&mut self) {
        let Some(mut live) = self.system_master.live.take() else {
            return;
        };
        if live.master.model == MasterModel::SystemVolume
            && let Some(stand_in) = live.heard.stand_in.clone()
        {
            let Master { level, muted, .. } = live.master;
            self.write_stand_in(&mut live.mirror, &stand_in, level.position, muted);
        }
        self.system_master.live = Some(live);
    }

    fn write_stand_in(
        &mut self,
        mirror: &mut Mirror,
        stand_in: &str,
        position: f64,
        muted: bool,
    ) -> bool {
        let written = self.write_volume(stand_in, position, muted);
        if written.is_ok()
            && let Some(level) = self.driver.level_reads_back(position as f32)
        {
            mirror.wrote(DeviceVolume {
                volume: Some(f64::from(level)),
                muted: Some(muted),
            });
        }
        written.is_ok()
    }

    /// Writes both parts of output `id`'s own volume that differ. The level
    /// goes first, so an unmute never plays the old one.
    fn write_volume(&mut self, id: &str, position: f64, muted: bool) -> Result<(), BackendError> {
        // Where a write shows only later, the reading may be older than it.
        let now = match self.driver.level_reads_back(position as f32) {
            Some(_) => None,
            None => self.driver.endpoint_volume(id).ok(),
        };
        let mut result = Ok(());
        if now.is_none_or(|now| now.level != position as f32) {
            result = self.driver.set_endpoint_level(id, position as f32);
        }
        if result.is_ok() && now.is_none_or(|now| now.muted != muted) {
            result = self.driver.set_endpoint_mute(id, muted);
        }
        if result.is_err() {
            self.log.log(|| {
                format!(
                    "master: the volume of output {} set to {:.0}%: {}",
                    label(&self.names, id),
                    position * 100.0,
                    outcome(&result)
                )
            });
        }
        result
    }

    /// D(v) after AudioSync wrote `position` to output `id`, read back where
    /// a write shows at once.
    fn written_db(&mut self, id: &str, position: f64) -> Option<f64> {
        match self.driver.level_reads_back(position as f32) {
            Some(level) => Some(position_db(f64::from(level) * 100.0)),
            None => self
                .driver
                .master_reading(id)
                .ok()
                .map(|reading| reading.level.db),
        }
    }

    /// The user moved or unmuted the master in AudioSync (S493, S496).
    fn write_master(&mut self, position: f64, muted: bool) {
        let Some(mut live) = self.system_master.live.take() else {
            return;
        };
        let heard = live.heard.clone();
        let mut taken = true;
        if let Some(stand_in) = &heard.stand_in {
            taken = self.write_stand_in(&mut live.mirror, stand_in, position, muted);
        }
        if live.master.model == MasterModel::SystemVolume {
            taken = self.write_volume(&heard.output, position, muted).is_ok();
            if taken && let Some(db) = self.written_db(&heard.output, position) {
                live.master.level.db = db;
            }
        }
        if taken {
            live.move_to(position, muted);
        }
        self.system_master.live = Some(live);
        self.master_moved();
    }

    /// Output `id`'s own volume changed in the system; `own` when only
    /// AudioSync's writes did it (S496).
    pub(super) fn follow_master(&mut self, id: &str, own: bool) {
        let Some(mut live) = self.system_master.live.take() else {
            return;
        };
        if self.follow_into(&mut live, id, own) {
            self.system_master.live = Some(live);
            self.master_moved();
        } else {
            self.system_master.live = Some(live);
        }
    }

    fn follow_into(&mut self, live: &mut Live, id: &str, own: bool) -> bool {
        let system = live.master.model == MasterModel::SystemVolume;
        let heard = live.heard.clone();
        if heard.stand_in.as_deref() == Some(id) {
            let Some(reading) = self.device_volumes.reading(id) else {
                return false;
            };
            let Some(DeviceVolume {
                volume: Some(position),
                muted: Some(muted),
            }) = live.mirror.seen(reading, own)
            else {
                return false;
            };
            if system {
                let _ = self.write_volume(&heard.output, position, muted);
                if let Some(db) = self.written_db(&heard.output, position) {
                    live.master.level.db = db;
                }
            }
            live.move_to(position, muted);
            return true;
        }
        if heard.output != id || !system {
            return false;
        }
        let Ok(reading) = self.driver.master_reading(id) else {
            return false;
        };
        live.master.level.db = reading.level.db;
        if heard.stand_in.is_none() {
            live.move_to(reading.level.position, reading.muted);
        }
        true
    }

    /// The master stands somewhere new: what is kept, every gain, and the
    /// windows.
    fn master_moved(&mut self) {
        let state = &mut self.system_master;
        let Some(live) = &state.live else {
            return;
        };
        let master = live.master;
        if master.model != MasterModel::SystemVolume {
            state.in_app = master.level.position * 100.0;
        }
        if live.heard.streaming
            && let Some(stored) = state.stored.as_mut()
        {
            stored.keep(master.saved(stored.saved()));
        }
        if !master.muted
            && master.level.position > 0.0
            && matches!(state.notice, Some(MasterNotice::Muted | MasterNotice::Zero))
        {
            state.notice = None;
        }
        if live.heard.streaming {
            let output = live.heard.output.clone();
            let gains = master.gains();
            // The slider position with that gain on S71's curve.
            let position = |gain: f64| 100.0 * gain.cbrt();
            self.policy
                .set_driven(Some((output, position(gains.default_output))));
            self.set_others_master(position(gains.others));
        }
        self.tell_master();
    }

    /// Tells the windows when what they show of the master changed.
    fn tell_master(&mut self) {
        let shown = Some((self.shown_master(), self.system_master_view()));
        if self.system_master.told != shown {
            self.system_master.told = shown;
            self.pending.push(BackendEvent::MasterChanged);
        }
    }

    /// Puts back the stand-in's own volume once the default has left it
    /// (S497).
    pub(super) fn put_back_stand_in(&mut self) {
        let Some((id, found)) = self.default_switch.take_owed() else {
            return;
        };
        let written = self.write_volume(&id, found.level, found.muted);
        self.log.log(|| {
            format!(
                "master: the volume of {} put back to {:.0}%: {}",
                label(&self.names, &id),
                found.level * 100.0,
                outcome(&written)
            )
        });
        self.system_master.check_soon();
    }

    /// The master slider's position, 0 to 100.
    pub(super) fn shown_master(&self) -> f64 {
        match &self.system_master.live {
            Some(live) if live.master.model != MasterModel::InAppMaster => {
                live.master.level.position * 100.0
            }
            _ => self.system_master.in_app,
        }
    }

    pub(super) fn move_master(&mut self, position: f64) {
        match &mut self.system_master.live {
            Some(live) if live.master.model != MasterModel::InAppMaster => {
                self.write_master(position / 100.0, false);
            }
            Some(live) => {
                live.move_to(position / 100.0, false);
                self.system_master.in_app = position;
                if self
                    .system_master
                    .live
                    .as_ref()
                    .is_some_and(|live| live.heard.streaming)
                {
                    self.master_moved();
                } else {
                    self.set_others_master(position);
                }
            }
            None => {
                self.system_master.in_app = position;
                self.set_others_master(position);
            }
        }
    }

    /// The row of a speaker switched on for the first time (S503): as loud as
    /// row 60 with no gain on top.
    pub(super) fn give_first_row(&mut self, id: &str, network: bool) {
        let Some(live) = &self.system_master.live else {
            return;
        };
        if live.master.model == MasterModel::InAppMaster || self.system_master.drives(id) {
            return;
        }
        // At 0 the last gain the others were heard with counts (S506).
        let last = self
            .system_master
            .stored
            .clone()
            .unwrap_or_default()
            .saved();
        let gain = live.master.saved(last).gain_db;
        if network {
            if let Some(airplay) = self.airplay.as_mut() {
                airplay.set_volume(id, first_network_row(gain));
            }
        } else {
            self.policy.set_volume(id, first_local_row(gain));
        }
    }

    /// Mutes or unmutes the computer; the position stays.
    pub(super) fn mute_system_master(&mut self, muted: bool) {
        if let Some(live) = &self.system_master.live
            && live.master.model != MasterModel::InAppMaster
        {
            self.write_master(live.master.level.position, muted);
        }
    }

    pub(super) fn system_master_view(&self) -> MasterView {
        let Some(live) = &self.system_master.live else {
            return MasterView::default();
        };
        let master = live.master;
        let system = master.model != MasterModel::InAppMaster;
        let silence = if system && master.muted {
            MasterSilence::Muted
        } else if system && master.level.position <= 0.0 {
            MasterSilence::Zero
        } else if master.held && live.heard.streaming {
            MasterSilence::Held
        } else {
            MasterSilence::None
        };
        MasterView {
            system,
            output: (master.model == MasterModel::SystemVolume).then(|| live.heard.output.clone()),
            silence,
            notice: self.system_master.notice,
        }
    }

    pub(super) fn close_master_notice(&mut self) {
        self.system_master.notice = None;
    }
}

impl Live {
    /// A move or an unmute ends the wait of the other speakers (S506).
    fn move_to(&mut self, position: f64, muted: bool) {
        let master = &mut self.master;
        if position != master.level.position || (master.muted && !muted) {
            master.held = false;
        }
        master.level.position = position;
        master.muted = muted;
        if master.model != MasterModel::SystemVolume {
            master.level.db = position_db(position * 100.0);
        }
    }
}

fn in_app_master(position: f64) -> Master {
    Master {
        model: MasterModel::InAppMaster,
        level: Level {
            position: position / 100.0,
            db: position_db(position),
        },
        offset: Offset::default(),
        muted: false,
        held: false,
    }
}
