//! The master as the default output's system volume through the C interface
//! (S493 to S507), for the host's control thread.
//!
//! The rules are in [`system_volume`]; this module only turns C values into
//! its types and back. Nothing here allocates. The mirror and the Linux
//! slider rounding stay out of it: the Mac has neither.

use super::guard;
use crate::policy::system_volume::{self, Arrival, Before, Master, MasterModel, SavedMaster};

/// [`MasterModel::SystemVolume`].
pub const MASTER_SYSTEM_VOLUME: u32 = 0;
/// [`MasterModel::StandInGain`].
pub const MASTER_STAND_IN_GAIN: u32 = 1;
/// [`MasterModel::InAppMaster`].
pub const MASTER_IN_APP: u32 = 2;

/// [`Before::FreshInstall`]: `saved` is ignored.
pub const MASTER_ARRIVAL_FRESH_INSTALL: u32 = 0;
/// The same output under the system volume model as when `saved` was made.
pub const MASTER_ARRIVAL_SAME: u32 = 1;
/// Another output or another model than when `saved` was made.
pub const MASTER_ARRIVAL_CHANGED: u32 = 2;

/// [`Master`]
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AscMaster {
    pub model: u32,
    pub level_db: f64,
    pub k_db: f64,
    pub muted: bool,
}

/// [`system_volume::MasterGains`]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AscMasterGains {
    pub default_output: f64,
    pub others: f64,
}

/// [`SavedMaster`]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AscSavedMaster {
    pub k_db: f64,
    pub gain_db: f64,
}

/// [`Arrival`]
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AscMasterArrival {
    pub arrival: u32,
    pub saved: AscSavedMaster,
    pub found_db: f64,
    pub folded: bool,
    pub has_row: bool,
    pub row: f64,
    pub played_direct: bool,
}

/// A level for the host to write, when `writes`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AscMasterWrite {
    pub writes: bool,
    pub level_db: f64,
}

/// [`system_volume::Settled`], when `settled`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AscMasterSettled {
    pub settled: bool,
    pub k_db: f64,
    pub has_row: bool,
    pub row: f64,
    pub notice: bool,
}

impl From<AscMaster> for Master {
    fn from(master: AscMaster) -> Self {
        Master {
            model: match master.model {
                MASTER_SYSTEM_VOLUME => MasterModel::SystemVolume,
                MASTER_STAND_IN_GAIN => MasterModel::StandInGain,
                _ => MasterModel::InAppMaster,
            },
            level_db: master.level_db,
            k_db: master.k_db,
            muted: master.muted,
        }
    }
}

impl From<Option<f64>> for AscMasterWrite {
    fn from(level: Option<f64>) -> Self {
        AscMasterWrite {
            writes: level.is_some(),
            level_db: level.unwrap_or(0.0),
        }
    }
}

/// The arrival, or `None` for an unknown arrival code.
fn arrival(from: AscMasterArrival) -> Option<Arrival> {
    let saved = SavedMaster {
        k_db: from.saved.k_db,
        gain_db: from.saved.gain_db,
    };
    Some(Arrival {
        before: match from.arrival {
            MASTER_ARRIVAL_FRESH_INSTALL => Before::FreshInstall,
            MASTER_ARRIVAL_SAME => saved.before(true),
            MASTER_ARRIVAL_CHANGED => saved.before(false),
            _ => return None,
        },
        found_db: from.found_db,
        folded: from.folded,
        row: from.has_row.then_some(from.row),
        played_direct: from.played_direct,
    })
}

/// [`system_volume::model`] as a `MASTER_` code.
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_model(readable: bool, stand_in: bool) -> u32 {
    guard(MASTER_IN_APP, || {
        match system_volume::model(readable, stand_in) {
            MasterModel::SystemVolume => MASTER_SYSTEM_VOLUME,
            MasterModel::StandInGain => MASTER_STAND_IN_GAIN,
            MasterModel::InAppMaster => MASTER_IN_APP,
        }
    })
}

/// [`Master::gains`]; an unknown model counts as the in-app master.
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_gains(master: AscMaster) -> AscMasterGains {
    guard(AscMasterGains::default(), || {
        let gains = Master::from(master).gains();
        AscMasterGains {
            default_output: gains.default_output,
            others: gains.others,
        }
    })
}

/// [`Master::saved`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_saved(master: AscMaster) -> AscSavedMaster {
    guard(AscSavedMaster::default(), || {
        let saved = Master::from(master).saved();
        AscSavedMaster {
            k_db: saved.k_db,
            gain_db: saved.gain_db,
        }
    })
}

/// [`system_volume::position_db`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_position_db(position: f64) -> f64 {
    guard(f64::NEG_INFINITY, || system_volume::position_db(position))
}

/// [`system_volume::master_for_gain`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_for_gain(gain_db: f64) -> f64 {
    guard(0.0, || system_volume::master_for_gain(gain_db))
}

/// [`Arrival::lower_to_db`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_lower_to(from: AscMasterArrival) -> AscMasterWrite {
    guard(AscMasterWrite::default(), || {
        arrival(from)
            .and_then(|arrival| arrival.lower_to_db())
            .into()
    })
}

/// [`system_volume::fold_step_down`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_fold_step_down(
    target_db: f64,
    read_back_db: f64,
    step_db: f64,
    lowest_db: f64,
) -> AscMasterWrite {
    guard(AscMasterWrite::default(), || {
        system_volume::fold_step_down(target_db, read_back_db, step_db, lowest_db).into()
    })
}

/// [`Arrival::settle`]; `wrote` says `read_back_db` follows a write.
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_settle(
    from: AscMasterArrival,
    wrote: bool,
    read_back_db: f64,
) -> AscMasterSettled {
    guard(AscMasterSettled::default(), || {
        arrival(from)
            .and_then(|arrival| arrival.settle(wrote.then_some(read_back_db)))
            .map_or(AscMasterSettled::default(), |settled| AscMasterSettled {
                settled: true,
                k_db: settled.k_db,
                has_row: settled.row.is_some(),
                row: settled.row.unwrap_or(0.0),
                notice: settled.notice,
            })
    })
}

/// [`system_volume::first_network_row`] for a `network` speaker, else
/// [`system_volume::first_local_row`].
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_first_row(network: bool, gain_db: f64) -> f64 {
    guard(crate::volume::DEFAULT_LOCAL_POSITION, || {
        if network {
            system_volume::first_network_row(gain_db)
        } else {
            system_volume::first_local_row(gain_db)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: S500, S502, S506, S507
    #[test]
    fn an_update_then_a_default_change_cross_the_boundary() {
        let after_update = AscMasterArrival {
            arrival: MASTER_ARRIVAL_CHANGED,
            saved: AscSavedMaster {
                k_db: 0.0,
                gain_db: asc_master_position_db(27.0),
            },
            found_db: -5.33,
            folded: false,
            has_row: true,
            row: 60.0,
            played_direct: false,
        };
        let write = asc_master_lower_to(after_update);
        assert!(write.writes && (write.level_db + 52.76).abs() < 0.01);
        let again = asc_master_fold_step_down(write.level_db, -52.5, 0.75, -65.25);
        assert_eq!(again.level_db, -53.25);
        let settled = asc_master_settle(after_update, true, -53.25);
        assert!(settled.settled && settled.notice && settled.has_row);
        assert_eq!(settled.row, 100.0);
        assert!((settled.k_db - 19.13).abs() < 0.01);

        let master = AscMaster {
            model: asc_master_model(true, false),
            level_db: -53.25,
            k_db: settled.k_db,
            muted: false,
        };
        let gains = asc_master_gains(master);
        assert_eq!(gains.default_output, 1.0);
        assert!((gains.others - 0.27f64.powi(3)).abs() < 1e-9);

        let headphones = AscMasterArrival {
            saved: asc_master_saved(master),
            found_db: -20.0,
            has_row: false,
            ..after_update
        };
        assert!(!asc_master_lower_to(headphones).writes);
        let moved = asc_master_settle(headphones, false, 0.0);
        assert!(!moved.notice);
        let after = asc_master_gains(AscMaster {
            level_db: -20.0,
            k_db: moved.k_db,
            ..master
        });
        assert!((after.others - gains.others).abs() < 1e-9);

        let relaunch = AscMasterArrival {
            arrival: MASTER_ARRIVAL_SAME,
            folded: true,
            ..after_update
        };
        assert_eq!(asc_master_settle(relaunch, false, 0.0).k_db, 0.0);
    }

    // covers: S503, S505
    #[test]
    fn the_other_calls_cross_the_boundary() {
        assert_eq!(asc_master_model(false, true), MASTER_STAND_IN_GAIN);
        assert_eq!(asc_master_model(false, false), MASTER_IN_APP);
        assert!((asc_master_for_gain(asc_master_position_db(27.0)) - 27.0).abs() < 1e-9);
        assert!((asc_master_first_row(true, -6.0) - 80.0).abs() < 1e-9);
        assert!((asc_master_first_row(false, -13.31) - 100.0).abs() < 0.01);
        let unknown = AscMasterArrival {
            arrival: 9,
            saved: AscSavedMaster::default(),
            found_db: -5.0,
            folded: false,
            has_row: true,
            row: 60.0,
            played_direct: false,
        };
        assert!(!asc_master_settle(unknown, false, 0.0).settled);
        assert!(!asc_master_lower_to(unknown).writes);
    }
}
