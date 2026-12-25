//! The master as the default output's system volume through the C interface
//! (S493 to S507, S545), for the host's control thread.
//!
//! The rules are in [`system_volume`]; this module only turns C values into
//! its types and back. Nothing here allocates. The mirror and the Linux
//! slider rounding stay out of it: the Mac has neither.

use std::time::Duration;

use super::{guard, host_slice};
use crate::policy::master_mute;
use crate::policy::system_volume::{
    self, Arrival, Before, Boot, FoldRecord, Level, Lower, Master, MasterModel, NextStart, Notice,
    Offset, SavedMaster, Step,
};

/// [`MasterModel::SystemVolume`].
pub const MASTER_SYSTEM_VOLUME: u32 = 0;
/// [`MasterModel::StandInGain`].
pub const MASTER_STAND_IN_GAIN: u32 = 1;
/// [`MasterModel::InAppMaster`].
pub const MASTER_IN_APP: u32 = 2;

/// [`Before::FreshInstall`]: `saved` is ignored.
pub const MASTER_ARRIVAL_FRESH_INSTALL: u32 = 0;
/// [`Before::Update`]: from `old_master`, `saved` is ignored.
pub const MASTER_ARRIVAL_UPDATE: u32 = 1;
/// [`Before::Same`]
pub const MASTER_ARRIVAL_SAME: u32 = 2;
/// [`Before::Changed`]
pub const MASTER_ARRIVAL_CHANGED: u32 = 3;

/// [`Notice::None`]
pub const MASTER_NOTICE_NONE: u32 = 0;
/// [`Notice::LowerNumber`]
pub const MASTER_NOTICE_LOWER_NUMBER: u32 = 1;
/// [`Notice::Silent`]
pub const MASTER_NOTICE_SILENT: u32 = 2;

/// [`NextStart::Waits`]
pub const MASTER_RECORD_WAITS: u32 = 0;
/// [`NextStart::Settles`]
pub const MASTER_RECORD_SETTLES: u32 = 1;
/// [`NextStart::AsksAgain`]
pub const MASTER_RECORD_ASKS_AGAIN: u32 = 2;
/// [`NextStart::Lost`]
pub const MASTER_RECORD_LOST: u32 = 3;
/// [`NextStart::Goes`]
pub const MASTER_RECORD_GOES: u32 = 4;
/// [`NextStart::Keeps`]
pub const MASTER_RECORD_KEEPS: u32 = 5;

/// [`Boot::Unknown`]
pub const MASTER_BOOT_UNKNOWN: u32 = 0;
/// [`Boot::Same`]
pub const MASTER_BOOT_SAME: u32 = 1;
/// [`Boot::Later`]
pub const MASTER_BOOT_LATER: u32 = 2;

/// [`Level`]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AscMasterLevel {
    pub position: f64,
    pub db: f64,
}

/// [`Offset`]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AscMasterOffset {
    pub k_db: f64,
    pub anchor_db: f64,
}

/// [`Master`]
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AscMaster {
    pub model: u32,
    pub level: AscMasterLevel,
    pub offset: AscMasterOffset,
    pub muted: bool,
    pub held: bool,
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
    pub offset: AscMasterOffset,
    pub gain_db: f64,
    pub position: f64,
    pub silent: bool,
}

/// [`Arrival`]
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AscMasterArrival {
    pub arrival: u32,
    pub old_master: f64,
    pub saved: AscSavedMaster,
    pub found: AscMasterLevel,
    pub muted: bool,
    pub lowest_db: f64,
    pub folded: bool,
    pub has_row: bool,
    pub row: f64,
    pub fell_db: f64,
}

/// A volume for the host to write, when `writes`: slider position 0 when
/// `to_zero`, else `level_db`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AscMasterWrite {
    pub writes: bool,
    pub to_zero: bool,
    pub level_db: f64,
}

/// [`system_volume::Settled`], when `settled`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AscMasterSettled {
    pub settled: bool,
    pub offset: AscMasterOffset,
    pub held: bool,
    pub saved: AscSavedMaster,
    pub has_row: bool,
    pub row: f64,
    pub notice: u32,
}

/// [`FoldRecord`]; `seen` counts once `confirmed`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AscMasterRecord {
    pub found: AscMasterLevel,
    pub asked: AscMasterLevel,
    pub gain_db: f64,
    pub fell_db: f64,
    pub row: f64,
    pub master: f64,
    pub confirmed: bool,
    pub seen: AscMasterLevel,
}

impl From<Level> for AscMasterLevel {
    fn from(level: Level) -> Self {
        AscMasterLevel {
            position: level.position,
            db: level.db,
        }
    }
}

impl From<AscMasterLevel> for Level {
    fn from(level: AscMasterLevel) -> Self {
        Level {
            position: level.position,
            db: level.db,
        }
    }
}

impl From<AscMasterOffset> for Offset {
    fn from(offset: AscMasterOffset) -> Self {
        Offset {
            k_db: offset.k_db,
            anchor_db: offset.anchor_db,
        }
    }
}

impl From<Offset> for AscMasterOffset {
    fn from(offset: Offset) -> Self {
        AscMasterOffset {
            k_db: offset.k_db,
            anchor_db: offset.anchor_db,
        }
    }
}

impl From<SavedMaster> for AscSavedMaster {
    fn from(saved: SavedMaster) -> Self {
        AscSavedMaster {
            offset: saved.offset.into(),
            gain_db: saved.gain_db,
            position: saved.position,
            silent: saved.silent,
        }
    }
}

impl From<AscSavedMaster> for SavedMaster {
    fn from(saved: AscSavedMaster) -> Self {
        SavedMaster {
            offset: saved.offset.into(),
            gain_db: saved.gain_db,
            position: saved.position,
            db: None,
            silent: saved.silent,
        }
    }
}

impl From<FoldRecord> for AscMasterRecord {
    fn from(record: FoldRecord) -> Self {
        AscMasterRecord {
            found: record.found.into(),
            asked: record.asked.into(),
            gain_db: record.gain_db,
            fell_db: record.fell_db,
            row: record.row,
            master: record.master,
            confirmed: record.seen.is_some(),
            seen: record.seen.map_or(AscMasterLevel::default(), Into::into),
        }
    }
}

impl From<AscMasterRecord> for FoldRecord {
    fn from(record: AscMasterRecord) -> Self {
        FoldRecord {
            found: record.found.into(),
            asked: record.asked.into(),
            gain_db: record.gain_db,
            fell_db: record.fell_db,
            row: record.row,
            master: record.master,
            seen: record.confirmed.then(|| record.seen.into()),
        }
    }
}

/// The model of a `MASTER_` code; an unknown one is the in-app master.
pub(super) fn master_model(code: u32) -> MasterModel {
    match code {
        MASTER_SYSTEM_VOLUME => MasterModel::SystemVolume,
        MASTER_STAND_IN_GAIN => MasterModel::StandInGain,
        _ => MasterModel::InAppMaster,
    }
}

impl From<AscMaster> for Master {
    fn from(master: AscMaster) -> Self {
        Master {
            model: master_model(master.model),
            level: master.level.into(),
            offset: master.offset.into(),
            muted: master.muted,
            held: master.held,
        }
    }
}

impl From<Option<Lower>> for AscMasterWrite {
    fn from(lower: Option<Lower>) -> Self {
        AscMasterWrite {
            writes: lower.is_some(),
            to_zero: lower == Some(Lower::Zero),
            level_db: match lower {
                Some(Lower::To(db)) => db,
                _ => 0.0,
            },
        }
    }
}

/// The arrival, or `None` for an unknown arrival code.
fn arrival(from: AscMasterArrival) -> Option<Arrival> {
    Some(Arrival {
        before: match from.arrival {
            MASTER_ARRIVAL_FRESH_INSTALL => Before::FreshInstall,
            MASTER_ARRIVAL_UPDATE => Before::Update {
                master: from.old_master,
            },
            MASTER_ARRIVAL_SAME => Before::Same(from.saved.into()),
            MASTER_ARRIVAL_CHANGED => Before::Changed(from.saved.into()),
            _ => return None,
        },
        found: from.found.into(),
        muted: from.muted,
        lowest_db: from.lowest_db,
        folded: from.folded,
        row: from.has_row.then_some(from.row),
        fell_db: from.fell_db,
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
pub extern "C" fn asc_master_saved(master: AscMaster, last: AscSavedMaster) -> AscSavedMaster {
    guard(last, || Master::from(master).saved(last.into()).into())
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

/// [`system_volume::turned_down`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_turned_down(began: AscMasterLevel, now: AscMasterLevel) -> f64 {
    guard(0.0, || system_volume::turned_down(began.into(), now.into()))
}

/// [`Arrival::lower`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_lower(from: AscMasterArrival) -> AscMasterWrite {
    guard(AscMasterWrite::default(), || {
        arrival(from).and_then(|arrival| arrival.lower()).into()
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
        system_volume::fold_step_down(target_db, read_back_db, step_db, lowest_db)
            .map(Lower::To)
            .into()
    })
}

/// [`Arrival::settle`]; `wrote` says `read_back` follows a write.
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_settle(
    from: AscMasterArrival,
    wrote: bool,
    read_back: AscMasterLevel,
) -> AscMasterSettled {
    guard(AscMasterSettled::default(), || {
        arrival(from)
            .and_then(|arrival| arrival.settle(wrote.then(|| read_back.into())))
            .map_or(AscMasterSettled::default(), |settled| AscMasterSettled {
                settled: true,
                offset: settled.offset.into(),
                held: settled.held,
                saved: settled.saved.into(),
                has_row: settled.row.is_some(),
                row: settled.row.unwrap_or(0.0),
                notice: match settled.notice {
                    Notice::None => MASTER_NOTICE_NONE,
                    Notice::LowerNumber => MASTER_NOTICE_LOWER_NUMBER,
                    Notice::Silent => MASTER_NOTICE_SILENT,
                },
            })
    })
}

/// [`Arrival::moved_row`].
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_moved_row(
    from: AscMasterArrival,
    row: f64,
    last: AscMasterLevel,
    now: AscMasterLevel,
) -> f64 {
    guard(row, || {
        arrival(from).map_or(row, |arrival| {
            arrival.moved_row(row, last.into(), now.into())
        })
    })
}

/// [`Arrival::preset_row`]; `wrote` as in [`asc_master_settle`].
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_preset_row(
    from: AscMasterArrival,
    wrote: bool,
    read_back: AscMasterLevel,
    row: f64,
) -> f64 {
    guard(row, || {
        arrival(from).map_or(row, |arrival| {
            arrival.preset_row(row, wrote.then(|| read_back.into()))
        })
    })
}

/// [`Arrival::loses_the_old_master`]; `wrote` as in [`asc_master_settle`].
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_loses_old(
    from: AscMasterArrival,
    wrote: bool,
    read_back: AscMasterLevel,
) -> bool {
    guard(false, || {
        arrival(from)
            .is_some_and(|arrival| arrival.loses_the_old_master(wrote.then(|| read_back.into())))
    })
}

/// [`Arrival::record`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_record(
    from: AscMasterArrival,
    asked: AscMasterLevel,
    master: f64,
) -> AscMasterRecord {
    guard(AscMasterRecord::default(), || {
        arrival(from).map_or(AscMasterRecord::default(), |arrival| {
            arrival.record(asked.into(), master).into()
        })
    })
}

/// [`FoldRecord::confirmed`]; not `confirmed` while the wait goes on.
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_record_confirmed(
    record: AscMasterRecord,
    over: AscMasterLevel,
    read: AscMasterLevel,
) -> AscMasterRecord {
    guard(AscMasterRecord::default(), || {
        let confirmed = FoldRecord::from(record).confirmed(over.into(), read.into());
        confirmed.map_or(AscMasterRecord::default(), Into::into)
    })
}

/// [`FoldRecord::counts`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_record_counts(
    record: AscMasterRecord,
    row: f64,
    master: f64,
    folded: bool,
) -> bool {
    guard(false, || {
        FoldRecord::from(record).counts(row, master, folded)
    })
}

/// [`FoldRecord::reads`] as a `MASTER_RECORD_` code, with [`Step::Db`] when
/// `step_in_db`.
///
/// # Safety
///
/// `moves` is null or holds `count` aligned levels that stay unchanged during
/// the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_master_record_reads(
    record: AscMasterRecord,
    moves: *const AscMasterLevel,
    count: usize,
    now: AscMasterLevel,
    stood_s: f64,
    step: f64,
    step_in_db: bool,
) -> u32 {
    guard(MASTER_RECORD_WAITS, || {
        // SAFETY: by the caller's contract null or `count` levels nothing
        // writes during the call.
        let moves = unsafe { host_slice(moves, count) }.unwrap_or(&[]);
        let moves = moves.iter().map(|level| Level::from(*level));
        let stood = Duration::try_from_secs_f64(stood_s).unwrap_or(Duration::ZERO);
        let step = coarsest_step(step, step_in_db);
        next_start(FoldRecord::from(record).reads(moves, now.into(), stood, step))
    })
}

fn coarsest_step(step: f64, in_db: bool) -> Step {
    if in_db {
        Step::Db(step)
    } else {
        Step::Position(step)
    }
}

/// [`FoldRecord::at_launch`] as a `MASTER_RECORD_` code, `boot` being a
/// `MASTER_BOOT_` one.
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_record_at_launch(
    record: AscMasterRecord,
    first: AscMasterLevel,
    now: AscMasterLevel,
    stood_s: f64,
    boot: u32,
    step: f64,
    step_in_db: bool,
) -> u32 {
    guard(MASTER_RECORD_WAITS, || {
        let stood = Duration::try_from_secs_f64(stood_s).unwrap_or(Duration::ZERO);
        let boot = match boot {
            MASTER_BOOT_SAME => Boot::Same,
            MASTER_BOOT_LATER => Boot::Later,
            _ => Boot::Unknown,
        };
        let step = coarsest_step(step, step_in_db);
        let record = FoldRecord::from(record);
        next_start(record.at_launch(first.into(), now.into(), stood, boot, step))
    })
}

fn next_start(next: NextStart) -> u32 {
    match next {
        NextStart::Waits => MASTER_RECORD_WAITS,
        NextStart::Settles => MASTER_RECORD_SETTLES,
        NextStart::AsksAgain => MASTER_RECORD_ASKS_AGAIN,
        NextStart::Lost => MASTER_RECORD_LOST,
        NextStart::Goes => MASTER_RECORD_GOES,
        NextStart::Keeps => MASTER_RECORD_KEEPS,
    }
}

/// [`FoldRecord::wait_gain_db`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_record_wait_gain_db(
    record: AscMasterRecord,
    now: AscMasterLevel,
) -> f64 {
    guard(f64::NEG_INFINITY, || {
        FoldRecord::from(record).wait_gain_db(now.into())
    })
}

/// [`FoldRecord::moved`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_record_moved(
    record: AscMasterRecord,
    level: AscMasterLevel,
) -> AscMasterRecord {
    guard(record, || {
        FoldRecord::from(record).moved(level.into()).into()
    })
}

/// [`FoldRecord::arrival`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_record_arrival(
    record: AscMasterRecord,
    from: AscMasterArrival,
) -> AscMasterArrival {
    guard(from, || {
        arrival(from).map_or(from, |now| {
            let fold = FoldRecord::from(record).arrival(now);
            AscMasterArrival {
                found: fold.found.into(),
                has_row: fold.row.is_some(),
                row: fold.row.unwrap_or(0.0),
                fell_db: fold.fell_db,
                ..from
            }
        })
    })
}

/// [`FoldRecord::lost_row`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_record_lost_row(
    record: AscMasterRecord,
    row: f64,
    now: AscMasterLevel,
) -> f64 {
    guard(row, || FoldRecord::from(record).lost_row(row, now.into()))
}

/// [`FoldRecord::lost_master`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_record_lost_master(
    record: AscMasterRecord,
    saved: AscSavedMaster,
    now: AscMasterLevel,
) -> AscSavedMaster {
    guard(saved, || {
        FoldRecord::from(record)
            .lost_master(saved.into(), now.into())
            .into()
    })
}

/// [`system_volume::others_position`]; a NaN `left` isn't known.
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_others_position(left: f64, last: AscSavedMaster) -> f64 {
    guard(0.0, || system_volume::others_position(left, last.into()))
}

/// [`system_volume::master_for_older`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_for_older(last: AscSavedMaster, now: AscMaster, here: bool) -> f64 {
    guard(0.0, || {
        system_volume::master_for_older(last.into(), now.into(), here)
    })
}

/// [`system_volume::master_after_older`], NaN for none.
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_after_older(left: f64, found: f64, last: AscSavedMaster) -> f64 {
    guard(f64::NAN, || {
        system_volume::master_after_older(left, found, last.into()).unwrap_or(f64::NAN)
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

/// [`master_mute::system_unmute_keeps`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_unmute_keeps(level: f64, muting: bool) -> bool {
    guard(false, || master_mute::system_unmute_keeps(level, muting))
}

/// [`master_mute::system_unmute_to`]; a level that isn't known is below 0.
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_unmute_to(this_output: f64, master: f64) -> f64 {
    let known = |level: f64| (level >= 0.0).then_some(level);
    guard(master_mute::SYSTEM_UNMUTE_STEP, || {
        master_mute::system_unmute_to(known(this_output), known(master))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(db: f64) -> AscMasterLevel {
        AscMasterLevel { position: 0.5, db }
    }

    fn update() -> AscMasterArrival {
        AscMasterArrival {
            arrival: MASTER_ARRIVAL_UPDATE,
            old_master: 27.0,
            saved: AscSavedMaster::default(),
            found: level(-5.33),
            muted: false,
            lowest_db: -64.5,
            folded: false,
            has_row: true,
            row: 60.0,
            fell_db: 0.0,
        }
    }

    // covers: S500, S502, S506, S507
    #[test]
    fn an_update_then_a_default_change_cross_the_boundary() {
        let write = asc_master_lower(update());
        assert!(write.writes && !write.to_zero && (write.level_db + 52.76).abs() < 0.01);
        let again = asc_master_fold_step_down(write.level_db, -52.5, 0.75, -64.5);
        assert_eq!(again.level_db, -53.25);
        let settled = asc_master_settle(update(), true, level(-53.25));
        assert!(settled.settled && settled.has_row && !settled.held);
        assert_eq!(settled.notice, MASTER_NOTICE_LOWER_NUMBER);
        assert_eq!(settled.row, 100.0);
        let muted = AscMasterArrival {
            muted: true,
            ..update()
        };
        let silent = asc_master_settle(muted, true, level(-53.25));
        assert_eq!(silent.notice, MASTER_NOTICE_SILENT);
        assert!((settled.offset.k_db - 19.13).abs() < 0.01);
        assert_eq!(settled.offset.anchor_db, -53.25);

        let master = AscMaster {
            model: asc_master_model(true, false),
            level: level(-53.25),
            offset: settled.offset,
            muted: false,
            held: false,
        };
        let gains = asc_master_gains(master);
        assert_eq!(gains.default_output, 1.0);
        assert!((gains.others - 0.27f64.powi(3)).abs() < 1e-9);

        // Dragged to 0 and then headphones: the gain from before, held.
        let heard = asc_master_saved(master, settled.saved);
        assert_eq!(heard, settled.saved);
        let zero = AscMaster {
            level: AscMasterLevel {
                position: 0.0,
                db: -65.25,
            },
            ..master
        };
        assert_eq!(asc_master_gains(zero).others, 0.0);
        let headphones = AscMasterArrival {
            arrival: MASTER_ARRIVAL_CHANGED,
            saved: asc_master_saved(zero, heard),
            found: level(-20.0),
            has_row: false,
            ..update()
        };
        assert!(!asc_master_lower(headphones).writes);
        let moved = asc_master_settle(headphones, false, level(0.0));
        assert!(moved.held && moved.notice == MASTER_NOTICE_NONE);
        let after = AscMaster {
            level: level(-20.0),
            offset: moved.offset,
            held: moved.held,
            ..master
        };
        assert_eq!(asc_master_gains(after).others, 0.0);
        let released = asc_master_gains(AscMaster {
            held: false,
            ..after
        });
        assert!((released.others - gains.others).abs() < 1e-9);

        let relaunch = AscMasterArrival {
            arrival: MASTER_ARRIVAL_SAME,
            saved: heard,
            folded: true,
            ..update()
        };
        let same = asc_master_settle(relaunch, false, level(0.0));
        assert_eq!(same.offset, settled.offset);
        let old_zero = AscMasterArrival {
            old_master: 0.0,
            ..update()
        };
        assert!(asc_master_lower(old_zero).to_zero);
        let fresh = AscMasterArrival {
            arrival: MASTER_ARRIVAL_FRESH_INSTALL,
            ..update()
        };
        assert_eq!(asc_master_preset_row(fresh, false, level(0.0), 40.0), 40.0);
        let fresh = asc_master_settle(fresh, false, level(0.0));
        assert_eq!(fresh.offset, AscMasterOffset::default());

        let fell_db = asc_master_turned_down(level(-5.33), level(-25.33));
        assert_eq!(fell_db, -20.0);
        let lower = AscMasterArrival {
            fell_db,
            ..update()
        };
        let lower = asc_master_settle(lower, true, level(-53.25));
        assert!((lower.offset.k_db - settled.offset.k_db - fell_db).abs() < 1e-9);
    }

    // covers: S516
    #[test]
    fn a_presets_row_of_the_folded_output_crosses_the_boundary() {
        let lower = asc_master_lower(update());
        let read_back = level(lower.level_db);
        let row = |row| asc_master_preset_row(update(), true, read_back, row);
        let settled = asc_master_settle(update(), true, read_back);
        assert!(settled.row > update().row);
        assert_eq!(row(update().row), settled.row);
        assert_eq!(row(0.0), 0.0);
        let found = update().found;
        let given = asc_master_settle(update(), true, found).row;
        let moved = |row| asc_master_moved_row(update(), row, found, read_back);
        assert_eq!(moved(given), settled.row);
        assert!(moved(given / 2.0) > given / 2.0);
        let zero = AscMasterLevel {
            position: 0.0,
            db: -65.25,
        };
        let old_zero = AscMasterArrival {
            old_master: 0.0,
            ..update()
        };
        assert_eq!(asc_master_preset_row(old_zero, true, zero, 30.0), 30.0);
        assert!(!asc_master_loses_old(update(), true, read_back));
        assert!(!asc_master_loses_old(old_zero, true, zero));
        assert!(asc_master_loses_old(old_zero, true, found), "it plays on");
    }

    // covers: S545
    #[test]
    fn a_folds_record_crosses_the_boundary() {
        let (asked, found) = (level(-53.25), update().found);
        let waited = AscMasterArrival {
            fell_db: -20.0,
            ..update()
        };
        let record = asc_master_record(waited, asked, 27.0);
        assert_eq!(record.fell_db, -20.0);
        assert_eq!(record.gain_db, asc_master_position_db(27.0) - 20.0);
        let record = asc_master_record(update(), asked, 27.0);
        assert_eq!((record.found, record.asked), (found, asked));
        assert_eq!((record.row, record.master), (60.0, 27.0));
        assert_eq!(record.gain_db, asc_master_position_db(27.0));
        let wait = asc_master_record_wait_gain_db;
        assert_eq!(wait(record, found), record.gain_db);
        let above = wait(record, level(-3.33)) - record.gain_db;
        assert!((above + 2.0).abs() < 1e-9);
        assert_eq!(asc_master_record_moved(record, asked), record);
        assert!(asc_master_record_counts(record, 60.0, 27.0, false));
        assert!(!asc_master_record_counts(record, 60.0, 27.0, true));
        let moves = [level(-3.0)];
        let reads = |record, now, stood_s| {
            // SAFETY: an array of this call's length.
            unsafe { asc_master_record_reads(record, moves.as_ptr(), 1, now, stood_s, 0.75, true) }
        };
        assert_eq!(reads(record, asked, 0.4), MASTER_RECORD_WAITS);
        assert_eq!(reads(record, asked, f64::NAN), MASTER_RECORD_WAITS);
        assert_eq!(reads(record, asked, 0.5), MASTER_RECORD_SETTLES);
        assert_eq!(reads(record, found, 0.5), MASTER_RECORD_ASKS_AGAIN);
        assert_eq!(reads(record, moves[0], 0.5), MASTER_RECORD_ASKS_AGAIN);
        assert_eq!(reads(record, level(-20.0), 0.5), MASTER_RECORD_GOES);

        let killed = AscMasterArrival {
            found: asked,
            ..update()
        };
        let fold = asc_master_record_arrival(record, killed);
        assert_eq!(fold, update());
        let kept = asc_master_settle(fold, true, asked);
        let unshown = asc_master_record_confirmed(record, found, found);
        assert!(unshown.confirmed && unshown.seen == found);
        let confirmed = asc_master_record_confirmed(record, found, asked);
        assert!(confirmed.confirmed && confirmed.seen == asked);
        assert_eq!(asc_master_record_arrival(confirmed, killed), killed);
        assert!(asc_master_record_counts(confirmed, 100.0, 0.0, true));
        let launch = |record, now, boot| {
            asc_master_record_at_launch(record, now, now, 0.5, boot, 0.75, true)
        };
        let [keeps, lost] = [MASTER_RECORD_KEEPS, MASTER_RECORD_LOST];
        for (boot, low, high) in [
            (MASTER_BOOT_SAME, keeps, keeps),
            (MASTER_BOOT_LATER, MASTER_RECORD_GOES, lost),
            (MASTER_BOOT_UNKNOWN, keeps, lost),
            (9, keeps, lost),
        ] {
            assert_eq!(launch(confirmed, asked, boot), low, "{boot}");
            assert_eq!(launch(confirmed, level(-20.0), boot), high, "{boot}");
            assert_eq!(launch(confirmed, found, boot), lost, "{boot}");
            assert_eq!(launch(record, found, boot), MASTER_RECORD_WAITS);
        }
        // The level the launch read first counts too.
        let same = MASTER_BOOT_SAME;
        let raised = level(-20.0);
        let next = asc_master_record_at_launch(confirmed, found, raised, 0.5, same, 0.75, true);
        assert_eq!(next, lost);
        let zero = AscMasterLevel::default();
        let at_zero = asc_master_record_moved(confirmed, zero);
        assert!(at_zero.confirmed && at_zero.seen == zero);
        let next = launch(at_zero, found, MASTER_BOOT_LATER);
        assert_eq!(next, MASTER_RECORD_ASKS_AGAIN);
        let not_yet = asc_master_record_confirmed(at_zero, found, found);
        assert_eq!(not_yet, AscMasterRecord::default());
        assert!(asc_master_record_confirmed(at_zero, found, zero).confirmed);
        let taken = asked.db - found.db;
        assert_eq!(wait(confirmed, found), taken);
        assert_eq!(wait(confirmed, asked), 0.0);
        let row = asc_master_record_lost_row(confirmed, 100.0, found);
        assert!((asc_master_position_db(row) - taken).abs() < 1e-9);
        let lost = asc_master_record_lost_master(confirmed, kept.saved, found);
        assert!((lost.offset.k_db + found.db - record.gain_db).abs() < 1e-9);
        assert_eq!(lost.offset.anchor_db, found.db);
    }

    // covers: S516
    #[test]
    fn a_visit_to_an_older_version_crosses_the_boundary() {
        let kept = AscSavedMaster {
            gain_db: asc_master_position_db(30.0),
            position: 0.5,
            ..AscSavedMaster::default()
        };
        assert_eq!(asc_master_others_position(20.0, kept), 20.0);
        assert!((asc_master_others_position(f64::NAN, kept) - 30.0).abs() < 1e-9);
        assert_eq!(asc_master_after_older(30.0, 10.0, kept), 10.0);
        assert!(asc_master_after_older(30.0, 30.0, kept).is_nan());
        let now = AscMaster {
            model: MASTER_SYSTEM_VOLUME,
            level: level(-6.0),
            offset: AscMasterOffset {
                k_db: 0.0,
                anchor_db: 0.0,
            },
            muted: false,
            held: false,
        };
        let six_under = asc_master_for_gain(-6.0);
        assert!((asc_master_for_older(kept, now, true) - six_under).abs() < 1e-9);
        assert!((asc_master_for_older(kept, now, false) - 30.0).abs() < 1e-9);
    }

    // covers: S503, S505
    #[test]
    fn the_other_calls_cross_the_boundary() {
        assert_eq!(asc_master_model(false, true), MASTER_STAND_IN_GAIN);
        assert_eq!(asc_master_model(false, false), MASTER_IN_APP);
        assert!((asc_master_for_gain(asc_master_position_db(27.0)) - 27.0).abs() < 1e-9);
        assert!((asc_master_first_row(true, -6.0) - 80.0).abs() < 1e-9);
        assert!((asc_master_first_row(false, -13.31) - 100.0).abs() < 0.01);
        assert!(asc_master_unmute_keeps(5.0, false) && !asc_master_unmute_keeps(4.0, false));
        assert!(asc_master_unmute_keeps(4.0, true));
        assert_eq!(asc_master_unmute_to(64.0, 30.0), 64.0);
        assert_eq!(asc_master_unmute_to(-1.0, 30.0), 30.0);
        assert_eq!(asc_master_unmute_to(-1.0, f64::NAN), 3.0);
        let unknown = AscMasterArrival {
            arrival: 9,
            ..update()
        };
        assert!(!asc_master_settle(unknown, false, level(0.0)).settled);
        assert!(!asc_master_lower(unknown).writes);
    }
}
