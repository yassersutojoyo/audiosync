//! The master as the system volume of the default output (S493 to S507).
//!
//! The host reads and writes the system's volumes; this module decides. D(v)
//! is the default output's slider position in dB as the system applies it,
//! mute left out. K is the one offset between D(v) and every other speaker's
//! gain: it changes only in [`settle`], never on a move of v.

use super::device_volume::DeviceVolume;

/// What the master is while a default output plays (S493, S505).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MasterModel {
    /// The default output's own volume.
    SystemVolume,
    /// The silent stand-in's slider, as a gain on every speaker.
    StandInGain,
    /// AudioSync's own master, as a gain on every speaker.
    InAppMaster,
}

/// The model for a default output whose volume is `readable` (with the mirror
/// also written and read back, S498), and whether a stand-in is the system's
/// default (S504, S505).
pub fn model(readable: bool, stand_in: bool) -> MasterModel {
    match (readable, stand_in) {
        (true, _) => MasterModel::SystemVolume,
        (false, true) => MasterModel::StandInGain,
        (false, false) => MasterModel::InAppMaster,
    }
}

/// G_m, the dB of a master or row position, 0 to 100, on the S70 curve; 0 is −∞.
pub fn position_db(position: f64) -> f64 {
    60.0 * (crate::volume::clamp_position(position) / 100.0).log10()
}

/// The master position, 0 to 100, that gives min(0, `gain_db`): what a change
/// into S505 writes.
pub fn master_for_gain(gain_db: f64) -> f64 {
    crate::volume::clamp_position(100.0 * 10f64.powf(gain_db.min(0.0) / 60.0))
}

/// min(0, `gain_db`), keeping a value that isn't a number.
fn capped(gain_db: f64) -> f64 {
    if gain_db > 0.0 { 0.0 } else { gain_db }
}

/// The master as it stands: `level_db` is D(v) in the system volume model and
/// [`position_db`] of the master in the other two, which have no K.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Master {
    pub model: MasterModel,
    pub level_db: f64,
    pub k_db: f64,
    /// The default output is muted; never part of a dB value.
    pub muted: bool,
}

/// The linear gains the master puts on top of the rows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MasterGains {
    pub default_output: f64,
    pub others: f64,
}

impl Master {
    /// g before its ceiling, in dB, the mute left out.
    pub fn gain_db(&self) -> f64 {
        match self.model {
            MasterModel::SystemVolume => self.level_db + self.k_db,
            MasterModel::StandInGain | MasterModel::InAppMaster => self.level_db,
        }
    }

    /// The gains for this master (S494, S500, S505); a level that isn't a
    /// number is silence.
    pub fn gains(&self) -> MasterGains {
        let gain = 10f64.powf(capped(self.gain_db()) / 20.0);
        let gain = if gain.is_nan() { 0.0 } else { gain };
        MasterGains {
            default_output: match self.model {
                MasterModel::SystemVolume => 1.0,
                MasterModel::StandInGain | MasterModel::InAppMaster => gain,
            },
            others: if self.muted { 0.0 } else { gain },
        }
    }

    /// What the host saves at a stop, and keeps as the default output changes.
    pub fn saved(&self) -> SavedMaster {
        SavedMaster {
            k_db: self.k_db,
            gain_db: self.gain_db(),
        }
    }
}

/// What the host stores, as plain numbers, beside the ID of the default
/// output it belongs to and the IDs of the outputs already folded (S506).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SavedMaster {
    pub k_db: f64,
    /// g at the last stop.
    pub gain_db: f64,
}

impl SavedMaster {
    /// What an arriving default output starts from: K itself when it is the
    /// same output under the system volume model as when this was saved,
    /// else g.
    pub fn before(&self, same_output_and_model: bool) -> Before {
        if same_output_and_model {
            Before::Offset(self.k_db)
        } else {
            Before::Gain(self.gain_db)
        }
    }
}

/// What the other speakers had before a default output arrives.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Before {
    /// A fresh install (S503).
    FreshInstall,
    /// Nothing changed since K was set.
    Offset(f64),
    /// g in dB: [`SavedMaster::gain_db`], or [`position_db`] of the old master
    /// at the first start after the update.
    Gain(f64),
}

/// A default output with a readable volume, at a start or a change (S502, S506).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Arrival {
    pub before: Before,
    /// D(v) as found.
    pub found_db: f64,
    /// This output went through [`settle`] before.
    pub folded: bool,
    /// The output's own row, when it had one before the update or was heard
    /// as an AudioSync speaker.
    pub row: Option<f64>,
    /// The output played the original sound itself, with no stand-in.
    pub played_direct: bool,
}

/// What an arrival leaves. The output counts as folded from here on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settled {
    pub k_db: f64,
    /// The output's new row, or `None` to leave it.
    pub row: Option<f64>,
    /// Show the one-time notice (S507).
    pub notice: bool,
}

/// Slack for float error when a position is rounded down.
const ROUND_SLACK: f64 = 1e-6;

impl Arrival {
    /// D_t, for an output whose row is folded.
    fn target_db(&self) -> Option<f64> {
        let (Before::Gain(gain), Some(row)) = (self.before, self.row) else {
            return None;
        };
        let folds = !self.folded && !self.played_direct;
        folds.then(|| self.found_db + capped(gain) + position_db(row))
    }

    /// The dB the host lowers the output's volume to, at or below it, before
    /// [`settle`](Arrival::settle); `None` writes nothing (S502 step 2). A row
    /// at 0 gives −∞, the device's lowest level.
    pub fn lower_to_db(&self) -> Option<f64> {
        // Without an offset to settle on, nothing may be written either.
        self.settle(None)?;
        self.target_db().filter(|target| *target < self.found_db)
    }

    /// K, the row and the notice, from D(v) read back after a write of
    /// [`lower_to_db`](Arrival::lower_to_db), `None` without one. `None` when
    /// a level is silence (−∞) or not a number: no offset fits one.
    pub fn settle(&self, read_back_db: Option<f64>) -> Option<Settled> {
        let level = read_back_db.unwrap_or(self.found_db);
        let k_db = match self.before {
            Before::FreshInstall => 0.0,
            Before::Offset(k) => k,
            Before::Gain(gain) => capped(gain) - level,
        };
        let row = match (self.before, self.target_db()) {
            (Before::Offset(_), _) => None,
            (_, Some(target)) if target < level => {
                Some((master_for_gain(target - level) + ROUND_SLACK).floor())
            }
            (Before::FreshInstall, _) | (_, Some(_)) => Some(100.0),
            _ => (!self.folded && self.row.is_none() && !self.played_direct).then_some(100.0),
        };
        k_db.is_finite().then_some(Settled {
            k_db,
            row,
            notice: level < self.found_db && self.target_db().is_some(),
        })
    }
}

/// The second write when a driver rounded the fold up: one step under
/// `read_back_db`, down to the device's `lowest_db`; `None` when the first
/// write holds (S502 step 2).
pub fn fold_step_down(
    target_db: f64,
    read_back_db: f64,
    step_db: f64,
    lowest_db: f64,
) -> Option<f64> {
    (read_back_db > target_db && read_back_db > lowest_db)
        .then(|| (read_back_db - step_db).max(lowest_db))
}

/// The slider position, 0 to 1, at or below `target_db` in whole percents, on
/// Linux (S502 step 2). It stops at 1 %: 0 is silence, and no offset fits it.
pub fn slider_at_or_below(target_db: f64) -> f64 {
    (master_for_gain(target_db) + ROUND_SLACK).floor().max(1.0) / 100.0
}

/// What the host copies to the replaced speaker when the stand-in reads
/// `seen` (S496), or `None` for AudioSync's own write: one `tagged` as its own
/// (Windows), or one that equals `last_written` (Linux).
pub fn mirror(
    seen: DeviceVolume,
    tagged: bool,
    last_written: Option<DeviceVolume>,
) -> Option<DeviceVolume> {
    (!tagged && last_written != Some(seen)).then_some(seen)
}

/// A new network speaker's row (S503): 12 dB under full on the −30 + 0.3 × s
/// line, with `gain_db` = min(0, D(v) + K) on top.
pub fn first_network_row(gain_db: f64) -> f64 {
    crate::volume::clamp_position(60.0 - gain_db.min(0.0) / 0.3)
}

/// A new local output's row (S503): as loud as row 60 with no gain on top.
pub fn first_local_row(gain_db: f64) -> f64 {
    crate::volume::clamp_position(
        crate::volume::DEFAULT_LOCAL_POSITION * 10f64.powf(-gain_db.min(0.0) / 60.0),
    )
}
