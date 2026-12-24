//! The master as the default output's system volume: what the settings file
//! keeps of it and what the windows show (S493 to S507). The decisions are
//! the core's (`audiosync_core::policy::system_volume`), and
//! `controller/system_master.rs` reads and writes the volumes.

use std::collections::{BTreeMap, BTreeSet};

use audiosync_core::policy::device_volume::DeviceVolume;
use audiosync_core::policy::system_volume::{Arrival, Level, MasterModel, Offset, SavedMaster};
use serde::{Deserialize, Serialize};

/// What the settings file keeps (S506). A file from before the update has
/// none at all; a fresh install has one without an `output`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredMaster {
    /// The default output the rest belongs to, by endpoint ID.
    pub output: Option<String>,
    /// The jack or port it played through, where the system says.
    pub port: Option<String>,
    /// Its volume was the master (S493), rather than a gain of AudioSync's.
    pub system_volume: bool,
    pub k_db: f64,
    pub anchor_db: f64,
    /// The other speakers' gain at the last position above 0, none while it
    /// isn't known.
    pub gain_db: Option<f64>,
    /// 0 to 1.
    pub position: f64,
    /// D(v) at that position, which tells levels above 100 % apart on Linux;
    /// none in a file from before it was kept.
    pub db: Option<f64>,
    pub silent: bool,
    /// Saved before the fold's write was read back, which a device may have
    /// rounded (S502).
    pub fold_unread: bool,
    /// The outputs whose row was folded into their system volume (S502).
    pub folded: BTreeSet<String>,
    /// The one-time notice was shown (S507).
    pub notice_shown: bool,
    pub unmute: UnmuteLevels,
    /// AudioSync's own master as this file has it, 0 to 100, where an older
    /// version may play the other speakers: another value there at the next
    /// start is an older version's (S516).
    pub in_app: Option<f64>,
    /// The outputs that were the master's, by endpoint ID (S529).
    pub followers: BTreeMap<String, StoredFollower>,
    /// The outputs AudioSync itself muted beside another and the system's sound
    /// went to since: until one reads unmuted or its user mutes it there, that
    /// mute isn't its user's (S526).
    pub own_mutes: BTreeSet<String>,
}

/// An output that was the master's and plays on beside another default output
/// (S529).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredFollower {
    /// Its own volume, 0 to 1 and in dB (none at 0), and its own mute.
    pub position: f64,
    pub db: Option<f64>,
    pub muted: bool,
    /// The other speakers' gain when it got that volume, 0 dB while none.
    pub gain_db: Option<f64>,
    /// What a stop gives back where that is another: the volume it was found
    /// at before it played (S472), or the one a start was setting as it was
    /// left (S529).
    pub found: Option<f64>,
    /// The position and mute AudioSync wrote last, until a stop gives back
    /// its own (S527).
    pub lowered: Option<(f64, bool)>,
}

/// The system volume's last levels, 0 to 100, for unmuting at 0 (S493).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnmuteLevels {
    /// By output, and port where it has one.
    pub outputs: BTreeMap<String, f64>,
    /// On any output.
    pub last: Option<f64>,
}

impl StoredMaster {
    pub fn saved(&self) -> SavedMaster {
        SavedMaster {
            offset: Offset {
                k_db: self.k_db,
                anchor_db: self.anchor_db,
            },
            gain_db: self.gain_db.unwrap_or(f64::NEG_INFINITY),
            position: self.position,
            db: self.db,
            silent: self.silent,
        }
    }

    pub fn keep(&mut self, saved: SavedMaster) {
        self.k_db = saved.offset.k_db;
        self.anchor_db = saved.offset.anchor_db;
        self.gain_db = saved.gain_db.is_finite().then_some(saved.gain_db);
        self.position = saved.position;
        self.db = saved.db;
        self.silent = saved.silent;
        self.fold_unread = false;
    }

    /// Counts `fold` as through before the output shows it (S502). Whether
    /// the others are silent stays as it is now, unless it goes to 0.
    pub fn keep_through(&mut self, fold: &RowFold) {
        let silent = self.silent || fold.read_back.is_some_and(|level| level.position <= 0.0);
        if let Some(settled) = fold.arrival.settle(fold.read_back) {
            self.keep(settled.saved);
            self.silent = silent;
            self.fold_unread = true;
        }
    }

    /// Without the values no session can have written.
    #[must_use]
    pub fn clamped(mut self) -> StoredMaster {
        if !self.k_db.is_finite() || !self.anchor_db.is_finite() {
            (self.k_db, self.anchor_db) = (0.0, 0.0);
        }
        self.gain_db = self.gain_db.filter(|gain| gain.is_finite());
        self.db = self.db.filter(|db| db.is_finite());
        self.position = if self.position.is_finite() {
            self.position.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let level = |level: &f64| (0.0..=100.0).contains(level);
        self.unmute.outputs.retain(|_, kept| level(kept));
        self.unmute.last = self.unmute.last.filter(level);
        self.in_app = self.in_app.filter(level);
        let position = |at: f64| (0.0..=1.0).contains(&at);
        self.followers.retain(|_, kept| {
            position(kept.position)
                && kept.found.is_none_or(position)
                && kept.lowered.is_none_or(|(at, _)| position(at))
        });
        for kept in self.followers.values_mut() {
            kept.db = kept.db.filter(|db| db.is_finite());
            kept.gain_db = kept.gain_db.filter(|gain| gain.is_finite());
        }
        self
    }
}

/// An output's fold (S502), for its rows in the presets (S516).
#[derive(Clone, Debug, PartialEq)]
pub struct RowFold {
    pub output: String,
    pub arrival: Arrival,
    pub read_back: Option<Level>,
    /// The output's own row before and after it.
    pub own: (f64, f64),
}

impl RowFold {
    pub fn row(&self, row: f64) -> f64 {
        self.arrival.preset_row(row, self.read_back)
    }

    /// What a preset's `row` is with this level after `last`, the same fold at
    /// another one. `before`: its row from before the fold, if it was there.
    pub fn row_after(&self, last: &RowFold, before: Option<f64>, row: f64) -> f64 {
        let level = |fold: &RowFold| fold.read_back.unwrap_or(fold.arrival.found);
        match before {
            // It goes on matching what the user gave the output since (S253).
            _ if row == self.own.0 && row != last.own.1 => self.own.1,
            Some(before) if last.row(before) == row => self.row(before),
            _ => self.arrival.moved_row(row, level(last), level(self)),
        }
    }

    /// Whether this is `last` again, with the level a device showed later.
    pub fn repeats(&self, last: &RowFold) -> bool {
        self.output == last.output && self.arrival == last.arrival
    }
}

/// Writes the master, the default output's row and its fold to the settings
/// file.
pub type FoldSaver = Box<dyn FnMut(&StoredMaster, f64, &RowFold) -> Result<(), String> + Send>;

/// Why speakers are silent at the master's doing, the first that applies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MasterSilence {
    #[default]
    None,
    /// The computer is muted.
    Muted,
    /// The computer's volume is 0.
    Zero,
    /// Every speaker but the default output waits for the next volume move
    /// or unmute (S506).
    Held,
}

/// The one-time notice (S507).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MasterNotice {
    /// The master reads `now` instead of `before`, 0 to 100.
    LowerNumber {
        before: f64,
        now: f64,
    },
    Muted,
    Zero,
}

/// The master as the windows show it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MasterView {
    /// The master is the system's volume slider, a stand-in's included.
    pub system: bool,
    /// The output whose own volume the master is.
    pub output: Option<String>,
    /// The default output, while its volume can't be read and the master is
    /// AudioSync's own (S505).
    pub own: Option<String>,
    pub silence: MasterSilence,
    /// How far under their rows the other speakers play, in whole dB, while
    /// the master is the system's volume and lets them sound.
    pub others_under_db: Option<i32>,
    pub notice: Option<MasterNotice>,
    /// Another one each time AudioSync itself puts the master on another
    /// number. A slider taken before that counts for nothing (S502).
    pub epoch: u32,
    /// The outputs that go down with the others in their own volume (S525),
    /// each at the volume and mute that are its user's.
    pub followers: BTreeMap<String, DeviceVolume>,
}

impl MasterView {
    /// For the presets, which keep a master only where it is AudioSync's
    /// own.
    pub fn model(&self) -> MasterModel {
        match (self.system, &self.output) {
            (_, Some(_)) => MasterModel::SystemVolume,
            (true, None) => MasterModel::StandInGain,
            (false, None) => MasterModel::InAppMaster,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: S506
    #[test]
    fn a_stored_master_comes_back_as_saved_and_an_unknown_gain_stays_unknown() {
        for gain_db in [-12.5, f64::NEG_INFINITY] {
            let saved = SavedMaster {
                offset: Offset {
                    k_db: -3.0,
                    anchor_db: -9.0,
                },
                gain_db,
                position: 0.4,
                db: Some(-23.9),
                silent: true,
            };
            let mut stored = StoredMaster::default();
            stored.keep(saved);
            let text = serde_json::to_string(&stored).unwrap();
            let read: StoredMaster = serde_json::from_str(&text).unwrap();
            assert_eq!(read.clamped().saved(), saved);
        }
    }
}
