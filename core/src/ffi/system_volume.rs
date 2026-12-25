//! The master as the default output's system volume through the C interface
//! (S493 to S507, S545), for the host's control thread.
//!
//! The rules are in [`system_volume`]; this module only turns C values into
//! its types and back. Nothing here allocates. The mirror and the Linux
//! slider rounding stay out of it: the Mac has neither.

use super::guard;
use crate::policy::master_mute;
use crate::policy::system_volume::{
    self, Arrival, Before, FoldNote, Level, Lower, Master, MasterModel, Noted, Notice, Offset,
    SavedMaster, Since, Step,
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

/// [`Noted::Stays`]
pub const MASTER_NOTE_STAYS: u32 = 0;
/// [`Noted::Rounded`]
pub const MASTER_NOTE_ROUNDED: u32 = 1;
/// [`Noted::Goes`]
pub const MASTER_NOTE_GOES: u32 = 2;
/// [`Noted::Lost`]
pub const MASTER_NOTE_LOST: u32 = 3;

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

/// [`FoldNote`]
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AscFoldNote {
    pub found: AscMasterLevel,
    pub last: AscMasterLevel,
    pub seen: bool,
}

/// [`Since`], `same_boot` counting only when `boot_known`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AscNoteSince {
    pub boot_known: bool,
    pub same_boot: bool,
    pub orderly: bool,
    pub away: bool,
    pub can_go_away: bool,
}

impl From<AscFoldNote> for FoldNote {
    fn from(note: AscFoldNote) -> Self {
        FoldNote {
            found: note.found.into(),
            last: note.last.into(),
            seen: note.seen,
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

/// [`FoldNote::reads`]; `step` is of the slider, or in dB with `step_in_db`.
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_note_reads(
    note: AscFoldNote,
    read: AscMasterLevel,
    since: AscNoteSince,
    step: f64,
    step_in_db: bool,
) -> u32 {
    let since = Since {
        same_boot: since.boot_known.then_some(since.same_boot),
        orderly: since.orderly,
        away: since.away,
        can_go_away: since.can_go_away,
    };
    let step = if step_in_db {
        Step::Db(step)
    } else {
        Step::Position(step)
    };
    guard(MASTER_NOTE_STAYS, || {
        match FoldNote::from(note).reads(read.into(), since, step) {
            Noted::Stays => MASTER_NOTE_STAYS,
            Noted::Rounded => MASTER_NOTE_ROUNDED,
            Noted::Goes => MASTER_NOTE_GOES,
            Noted::Lost => MASTER_NOTE_LOST,
        }
    })
}

/// [`FoldNote::arrival`]'s [`preset_row`](Arrival::preset_row)
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_note_row(
    note: AscFoldNote,
    read: AscMasterLevel,
    own_row: f64,
    row: f64,
) -> f64 {
    guard(row, || {
        FoldNote::from(note)
            .arrival(own_row)
            .preset_row(row, Some(read.into()))
    })
}

/// [`FoldNote::lost_master`]
#[unsafe(no_mangle)]
pub extern "C" fn asc_master_note_saved(
    note: AscFoldNote,
    read: AscMasterLevel,
    saved: AscSavedMaster,
) -> AscSavedMaster {
    guard(saved, || {
        FoldNote::from(note)
            .lost_master(saved.into(), read.into())
            .into()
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

    // covers: S545
    #[test]
    fn a_folds_note_crosses_the_boundary() {
        let note = AscFoldNote {
            found: level(-5.33),
            last: level(-53.25),
            seen: true,
        };
        let since = AscNoteSince {
            boot_known: true,
            same_boot: false,
            orderly: true,
            away: false,
            can_go_away: false,
        };
        let reads = |note, db, since| asc_master_note_reads(note, level(db), since, 0.75, true);
        assert_eq!(reads(note, -5.33, since), MASTER_NOTE_LOST);
        assert_eq!(reads(note, -53.25, since), MASTER_NOTE_GOES);
        assert_eq!(reads(note, -20.0, since), MASTER_NOTE_STAYS);
        let cut = AscNoteSince {
            orderly: false,
            ..since
        };
        assert_eq!(reads(note, -20.0, cut), MASTER_NOTE_LOST);
        let here = AscNoteSince {
            same_boot: true,
            ..since
        };
        assert_eq!(reads(note, -5.33, here), MASTER_NOTE_STAYS);
        let unknown = AscNoteSince {
            boot_known: false,
            ..here
        };
        assert_eq!(reads(note, -5.33, unknown), MASTER_NOTE_LOST);
        for back in [
            AscNoteSince { away: true, ..here },
            AscNoteSince {
                can_go_away: true,
                ..here
            },
        ] {
            assert_eq!(reads(note, -5.33, back), MASTER_NOTE_LOST);
        }
        let unseen = AscFoldNote {
            seen: false,
            ..note
        };
        assert_eq!(reads(unseen, -53.0, here), MASTER_NOTE_ROUNDED);
        // The step of a slider: both levels stand at the same place on it.
        assert_eq!(
            asc_master_note_reads(note, level(-5.33), here, 0.01, false),
            MASTER_NOTE_STAYS
        );

        // 47.92 dB under row 100, and under 60 in a preset.
        assert_eq!(asc_master_note_row(note, level(-5.33), 100.0, 100.0), 15.0);
        let preset = asc_master_note_row(note, level(-5.33), 100.0, 60.0);
        assert!(
            (asc_master_position_db(60.0) - asc_master_position_db(preset) - 47.92).abs() < 0.01
        );
        let saved = AscSavedMaster {
            offset: AscMasterOffset {
                k_db: 19.13,
                anchor_db: -53.25,
            },
            gain_db: -34.12,
            position: 0.1,
            silent: false,
        };
        let lost = asc_master_note_saved(note, level(-5.33), saved);
        assert!((lost.offset.k_db + 28.79).abs() < 0.01);
        assert_eq!((lost.offset.anchor_db, lost.position), (-5.33, 0.5));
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
