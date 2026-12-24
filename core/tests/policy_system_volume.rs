//! The master as the default output's system volume (S493 to S507): the fold
//! at the first start, the other speakers' gains, default changes and the
//! mirror.

use std::time::Duration;

use audiosync_core::policy::device_volume::DeviceVolume;
use audiosync_core::policy::system_volume::*;

/// A Windows output whose driver rounds to its 0.75 dB steps.
const STEP: f64 = 0.75;
const LOWEST: f64 = -65.25;
/// The lowest level above position 0.
const FLOOR: f64 = LOWEST + STEP;

fn driver_rounds(db: f64) -> f64 {
    ((db - LOWEST) / STEP).round().max(0.0) * STEP + LOWEST
}

/// The output's levels in dB, lowest first.
fn levels() -> Vec<f64> {
    (0..=87).map(|n| LOWEST + STEP * f64::from(n)).collect()
}

fn near(a: f64, b: f64, within: f64) -> bool {
    (a - b).abs() <= within
}

/// The level at `db`; the range's lowest is position 0.
fn at(db: f64) -> Level {
    let position = if db == LOWEST { 0.0 } else { 0.5 };
    Level { position, db }
}

/// Position 0, with the finite dB Windows and the Mac report there.
const ZERO: Level = Level {
    position: 0.0,
    db: LOWEST,
};

/// What is kept of others at `gain_db`.
fn kept(gain_db: f64) -> SavedMaster {
    SavedMaster {
        gain_db,
        position: 0.5,
        ..SavedMaster::default()
    }
}

fn update(master: f64, found_db: f64, row: Option<f64>) -> Arrival {
    Arrival {
        before: Before::Update { master },
        found: at(found_db),
        muted: false,
        lowest_db: FLOOR,
        folded: false,
        row,
        fell_db: 0.0,
    }
}

fn change(gain_db: f64, found_db: f64, row: Option<f64>) -> Arrival {
    Arrival {
        before: Before::Changed(kept(gain_db)),
        ..update(0.0, found_db, row)
    }
}

fn system(db: f64, offset: Offset) -> Master {
    Master {
        model: MasterModel::SystemVolume,
        level: at(db),
        offset,
        muted: false,
        held: false,
    }
}

fn offset(k_db: f64, anchor_db: f64) -> Offset {
    Offset { k_db, anchor_db }
}

fn others_db(master: Master) -> f64 {
    20.0 * master.gains().others.log10()
}

fn target(arrival: Arrival) -> f64 {
    match arrival.lower() {
        Some(Lower::To(db)) => db,
        other => panic!("{other:?}"),
    }
}

/// Writes the fold as a Windows host does and gives the level and the result.
fn fold(arrival: Arrival) -> (f64, Settled) {
    let target = target(arrival);
    let mut level = driver_rounds(target);
    if let Some(lower) = fold_step_down(target, level, STEP, FLOOR) {
        level = driver_rounds(lower);
    }
    (level, arrival.settle(Some(at(level))).unwrap())
}

// covers: S502, S507
#[test]
fn the_first_start_after_the_update_keeps_every_level() {
    // The old master, the level after the fold, K.
    for (master, level, k) in [(27.0, -53.25, 19.13), (100.0, -18.75, 18.75)] {
        let old = position_db(master);
        let (got, settled) = fold(update(master, -5.33, Some(60.0)));
        assert_eq!(got, level);
        assert!(near(settled.offset.k_db, k, 0.005), "{settled:?}");
        assert_eq!(settled.row, Some(100.0));
        assert!(settled.notice == Notice::LowerNumber && !settled.held);
        assert!(near(others_db(system(got, settled.offset)), old, 1e-9));
        // The output itself: at most a driver step quieter, never louder.
        let before = -5.33 + old + position_db(60.0);
        assert!(got <= before && got > before - STEP);
        let ten_down = others_db(system(got - 10.0, settled.offset));
        assert!(near(ten_down, old - 10.0, 1e-9));
        let ten_up = others_db(system(got + 10.0, settled.offset));
        assert!(near(ten_up, (old + 10.0).min(0.0), 1e-9));
    }
}

// covers: S502
#[test]
fn turning_the_output_down_while_the_fold_waits_lowers_the_others_and_not_the_fold() {
    let (began, old, row) = (at(-9.0), position_db(80.0), Some(60.0));
    for (now, fell) in [(-42.0, -33.0), (-9.0, 0.0), (-3.0, 0.0)] {
        assert_eq!(turned_down(began, at(now)), fell);
        for from in [update(80.0, now, row), change(old, now, row)] {
            let arrival = Arrival {
                fell_db: fell,
                ..from
            };
            let (level, settled) = fold(arrival);
            assert_eq!(level, fold(from).0);
            let others = others_db(system(level, settled.offset));
            assert!(near(others, old + fell, 1e-9));
            assert!(near(settled.saved.gain_db, old + fell, 1e-9));
        }
    }
    assert_eq!(turned_down(ZERO, at(-42.0)), 0.0);
    assert_eq!(turned_down(began, ZERO), 0.0);
}

// covers: S502
#[test]
fn a_linux_fold_rounds_the_slider_down_to_a_percent() {
    for (master, slider, k) in [(27.0, 0.11, 23.40), (100.0, 0.42, 22.61)] {
        let arrival = update(master, position_db(70.0), Some(60.0));
        let got = slider_at_or_below(target(arrival), 0.7);
        assert_eq!(got, slider);
        let settled = arrival.settle(Some(at(position_db(got * 100.0)))).unwrap();
        assert!(near(settled.offset.k_db, k, 0.005), "{settled:?}");
    }
    assert_eq!(slider_at_or_below(-150.0, 0.7), 0.01);
}

// covers: S502
#[test]
fn a_linux_slider_under_a_percent_is_never_raised() {
    let found = 0.005;
    let arrival = Arrival {
        lowest_db: position_db(1.0),
        ..update(100.0, position_db(0.5), Some(60.0))
    };
    assert_eq!(slider_at_or_below(-150.0, found), found);
    let settled = arrival.settle(Some(arrival.found)).unwrap();
    assert_eq!((settled.row, settled.notice), (Some(60.0), Notice::None));
}

// covers: S502, S507
#[test]
fn what_the_output_cannot_go_down_to_stays_on_its_row() {
    let target = -60.0 + position_db(60.0);
    let (level, settled) = fold(update(100.0, -60.0, Some(60.0)));
    assert_eq!(level, FLOOR);
    let row = settled.row.unwrap();
    assert_eq!(row, row.floor());
    assert!(level + position_db(row) <= target);
    assert!(level + position_db(row + 1.0) > target);
    assert_eq!(settled.offset.k_db, -FLOOR);

    // Below the range: position 0 would silence every other speaker.
    let (level, settled) = fold(update(27.0, -20.0, Some(60.0)));
    assert_eq!(level, FLOOR);
    let target = -20.0 + position_db(27.0) + position_db(60.0);
    assert!(level + position_db(settled.row.unwrap()) <= target);
    let others = others_db(system(level, settled.offset));
    assert!(near(others, position_db(27.0), 1e-9));

    // A device that refuses the write: the whole fold stays on the row.
    let refused = update(100.0, -5.0, Some(60.0))
        .settle(Some(at(-5.0)))
        .unwrap();
    assert_eq!((refused.row, refused.notice), (Some(60.0), Notice::None));
}

// covers: S502
#[test]
fn a_float32_read_back_at_the_target_leaves_row_100() {
    let folding = update(100.0, -5.0, Some(60.0));
    let target = target(folding);
    let settled = folding.settle(Some(at(target + 2e-6))).unwrap();
    assert_eq!(settled.row, Some(100.0));
    assert_eq!(fold_step_down(target, target + 2e-6, STEP, FLOOR), None);
}

// covers: S502, S507
#[test]
fn nothing_to_fold_writes_nothing() {
    let full = update(100.0, -5.33, Some(100.0));
    assert_eq!(full.lower(), None);
    let settled = full.settle(None).unwrap();
    assert_eq!((settled.offset.k_db, settled.notice), (5.33, Notice::None));

    let folded = Arrival {
        folded: true,
        ..change(-20.0, -5.0, Some(60.0))
    };
    assert_eq!(folded.lower(), None);
    let settled = folded.settle(None).unwrap();
    assert_eq!((settled.offset.k_db, settled.row), (-15.0, None));
    assert_eq!(settled.notice, Notice::None);
}

// covers: S506, S502, S507
#[test]
fn an_output_never_heard_through_its_row_is_not_written_and_gets_row_100() {
    let met = change(-12.0, -30.0, None);
    assert_eq!(met.lower(), None);
    let settled = met.settle(None).unwrap();
    assert_eq!((settled.offset.k_db, settled.row), (18.0, Some(100.0)));
    assert_eq!(settled.notice, Notice::None);
}

// covers: S502
#[test]
fn an_output_at_row_0_is_left_as_it_is() {
    let silent = update(50.0, -5.0, Some(0.0));
    assert_eq!(silent.lower(), None);
    let settled = silent.settle(None).unwrap();
    assert_eq!((settled.row, settled.notice), (None, Notice::None));
    assert!(near(settled.offset.k_db, position_db(50.0) + 5.0, 1e-9));
}

// covers: S502, S500
#[test]
fn an_old_master_at_0_takes_the_slider_to_0() {
    let muted = update(0.0, -5.0, Some(60.0));
    assert_eq!(muted.lower(), Some(Lower::Zero));
    let settled = muted.settle(Some(ZERO)).unwrap();
    assert_eq!((settled.row, settled.notice), (Some(100.0), Notice::Silent));
    assert_eq!(settled.offset, Offset::default());
    let master = Master {
        level: ZERO,
        ..system(0.0, settled.offset)
    };
    assert_eq!(master.gains().others, 0.0);
    // Raised, the others follow the slider's own law.
    for level in [LOWEST + STEP, -20.0, -5.0, 0.0] {
        assert!(near(others_db(system(level, settled.offset)), level, 1e-9));
    }

    // At row 0 too, the slider goes to 0 and the row stays.
    let both = update(0.0, -5.0, Some(0.0));
    assert_eq!(both.lower(), Some(Lower::Zero));
    let settled = both.settle(Some(ZERO)).unwrap();
    assert_eq!((settled.offset, settled.row), (Offset::default(), None));
}

// covers: S502
#[test]
fn a_remainder_under_one_percent_leaves_row_1_and_never_silences_the_output() {
    let (level, settled) = fold(update(27.0, -60.0, Some(1.0)));
    assert_eq!((level, settled.row), (FLOOR, Some(1.0)));
}

// covers: S502, S506
#[test]
fn after_an_old_master_at_0_a_volume_left_up_brings_the_others_in_at_its_own_level() {
    let found = position_db(50.0);
    let headphones = update(0.0, found, None);
    assert_eq!(headphones.lower(), None);
    let met = headphones.settle(None).unwrap();
    // A device that refuses the write to 0 is left up the same way.
    let refused = update(0.0, found, Some(60.0))
        .settle(Some(at(found)))
        .unwrap();
    for settled in [met, refused] {
        assert_eq!(settled.row, Some(100.0));
        let held = Master {
            held: settled.held,
            ..system(found, settled.offset)
        };
        assert_eq!(held.gains().others, 0.0);
        for level in [position_db(52.0), found, position_db(48.0)] {
            let others = others_db(system(level, settled.offset));
            assert!(near(others, level, 1e-9), "{others} at {level}");
        }
    }
}

// covers: S502
#[test]
fn an_old_master_at_0_whose_write_to_0_is_refused_leaves_the_output_at_row_100() {
    let found = position_db(50.0);
    let refused = update(0.0, found, Some(60.0));
    assert_eq!(refused.lower(), Some(Lower::Zero));
    // Row 1 would leave the computer's own speaker all but silent at any volume.
    for read_back in [None, Some(at(found))] {
        let settled = refused.settle(read_back).unwrap();
        assert_eq!(settled.row, Some(100.0), "read back {read_back:?}");
    }
}

// covers: S507, S500
#[test]
fn a_first_start_found_silent_says_so_and_the_first_move_or_unmute_brings_the_others_in() {
    let muted = |arrival| Arrival {
        muted: true,
        ..arrival
    };
    // Muted: folded as ever, but the notice names the silence.
    let (level, settled) = fold(muted(update(27.0, -5.33, Some(60.0))));
    assert_eq!(settled.notice, Notice::Silent);
    let silent = Master {
        muted: true,
        ..system(level, settled.offset)
    };
    assert_eq!(silent.gains().others, 0.0);
    let heard = others_db(system(level, settled.offset));
    assert!(near(heard, position_db(27.0), 1e-9));

    // Muted with nothing to fold.
    let headphones = muted(update(100.0, -20.0, None));
    assert_eq!(headphones.settle(None).unwrap().notice, Notice::Silent);

    // At position 0: the first step up brings the others in at its own level.
    let zero = Arrival {
        found: ZERO,
        ..update(27.0, 0.0, Some(60.0))
    };
    let settled = zero.settle(None).unwrap();
    assert_eq!(settled.notice, Notice::Silent);
    let heard = others_db(system(FLOOR, settled.offset));
    assert!(near(heard, FLOOR, 1e-9));

    // Only the first start after the update says it.
    for before in [
        Before::FreshInstall,
        Before::Same(kept(-10.0)),
        Before::Changed(kept(-10.0)),
    ] {
        for arrival in [zero, headphones] {
            let later = Arrival { before, ..arrival };
            assert_eq!(later.settle(None).unwrap().notice, Notice::None);
        }
    }
}

// covers: S506
#[test]
fn a_default_change_between_outputs_15_db_apart_moves_no_other_speaker() {
    let mut master = system(-25.0, offset(12.0, -30.0));
    for level in [-10.0, -25.0, -10.0] {
        let before = others_db(master);
        let arrival = Arrival {
            before: Before::Changed(master.saved(SavedMaster::default())),
            folded: true,
            ..change(0.0, level, Some(100.0))
        };
        master = system(level, arrival.settle(None).unwrap().offset);
        assert!(near(others_db(master), before, 0.5));
    }
}

// covers: S500, S506
#[test]
fn a_change_that_leaves_the_others_low_lets_them_reach_0_db_at_the_top() {
    let anchor = -5.0;
    let line = change(-60.0, anchor, None).settle(None).unwrap().offset;
    let gain = |db: f64| others_db(system(db, line));
    assert!(near(gain(anchor), -60.0, 0.5));
    assert!(near(gain(0.0), 0.0, 1e-9));
    // Equal steps below the anchor.
    for db in [-5.0, -20.0, -44.0] {
        assert!(near(gain(db) - gain(db - STEP), STEP, 1e-9));
    }
    // Louder at every step up, and the same at each position on the way down.
    let heard = &levels()[1..];
    let up: Vec<f64> = heard.iter().map(|db| gain(*db)).collect();
    assert!(up.windows(2).all(|pair| pair[0] < pair[1]));
    for (db, up) in heard.iter().zip(&up).rev() {
        assert!(near(gain(*db), *up, 0.1));
    }
    // The line is kept over a stop and a start.
    let saved = system(-2.0, line).saved(SavedMaster::default());
    assert!(near(saved.gain_db, -24.0, 1e-9));
    let same = Arrival {
        before: Before::Same(saved),
        ..change(0.0, -1.0, None)
    };
    assert_eq!(same.settle(None).unwrap().offset, line);
}

// covers: S500
#[test]
fn a_new_default_at_its_top_leaves_the_others_where_they_were() {
    let line = change(-20.0, 0.0, None).settle(None).unwrap().offset;
    assert!(near(others_db(system(0.0, line)), -20.0, 1e-9));
    assert!(near(others_db(system(-6.0, line)), -26.0, 1e-9));
}

// covers: S506, S500
#[test]
fn a_muted_old_or_new_default_changes_no_offset() {
    let heard = system(-25.0, offset(12.0, -30.0));
    let muted = Master {
        muted: true,
        ..heard
    };
    assert_eq!(muted.gains().others, 0.0);
    assert_eq!(muted.gains().default_output, 1.0);
    let last = SavedMaster::default();
    assert_eq!(muted.saved(last), heard.saved(last));
}

// covers: S500, S506
#[test]
fn position_0_is_a_flag_and_its_db_counts_nowhere() {
    let heard = system(-25.0, offset(12.0, -30.0));
    let last = heard.saved(SavedMaster::default());
    for db in [LOWEST, f64::NEG_INFINITY] {
        let zero = Master {
            level: Level { position: 0.0, db },
            ..heard
        };
        assert_eq!(zero.gains().others, 0.0);
        let saved = zero.saved(last);
        assert_eq!((saved.gain_db, saved.silent), (-13.0, true));

        // Headphones: the gain from before, silent until the user acts.
        let arrival = Arrival {
            before: Before::Changed(saved),
            ..change(0.0, -20.0, None)
        };
        let settled = arrival.settle(None).unwrap();
        assert!(settled.held);
        let held = Master {
            held: true,
            ..system(-20.0, settled.offset)
        };
        assert_eq!(held.gains().others, 0.0);
        assert_eq!(held.gains().default_output, 1.0);
        let released = Master {
            held: false,
            ..held
        };
        assert!(near(others_db(released), -13.0, 1e-9));

        // Stopped while held, the hold lasts unless v moved meanwhile.
        let again = Arrival {
            before: Before::Same(held.saved(saved)),
            ..arrival
        };
        assert!(again.settle(None).unwrap().held);
        let moved = Arrival {
            found: Level {
                position: 0.6,
                db: -15.0,
            },
            ..again
        };
        assert!(!moved.settle(None).unwrap().held);
    }
}

// covers: S502, S506
#[test]
fn a_first_start_found_at_0_moves_the_row_to_100_and_keeps_the_old_masters_gain() {
    let found = |master| Arrival {
        found: ZERO,
        ..update(master, 0.0, Some(60.0))
    };
    assert_eq!(found(27.0).lower(), None);
    let settled = found(27.0).settle(None).unwrap();
    assert_eq!((settled.row, settled.notice), (Some(100.0), Notice::Silent));

    // Headphones at -20 dB, then one step up: the old master's gain, not full.
    let headphones = |saved| {
        let arrival = Arrival {
            before: Before::Changed(saved),
            ..change(0.0, -20.0, None)
        };
        let settled = arrival.settle(None).unwrap();
        assert!(settled.held);
        others_db(system(-20.0, settled.offset))
    };
    assert!(near(headphones(settled.saved), position_db(27.0), 1e-9));
    // After an old master at 0 there is no such gain, only the slider's law.
    let silenced = found(0.0).settle(None).unwrap();
    assert!(near(headphones(silenced.saved), -20.0, 1e-9));
}

// covers: S500
#[test]
fn an_anchor_a_float32_under_the_top_is_the_top() {
    let line = offset(-20.0, -2e-6);
    assert!(near(others_db(system(0.0, line)), -20.0, 1e-4));
}

// covers: S506
#[test]
fn a_new_default_found_at_0_starts_without_an_offset() {
    for db in [LOWEST, f64::NEG_INFINITY] {
        let arrival = Arrival {
            found: Level { position: 0.0, db },
            ..change(-20.0, 0.0, Some(60.0))
        };
        assert_eq!(arrival.lower(), None);
        let settled = arrival.settle(None).unwrap();
        assert_eq!(settled.offset, Offset::default());
        assert_eq!(settled.row, Some(100.0));
        assert_eq!(settled.saved.gain_db, -20.0);
    }
}

// covers: S506
#[test]
fn between_sessions_the_same_output_keeps_k_and_another_takes_the_last_gain() {
    let saved = system(-25.0, offset(12.0, -30.0)).saved(SavedMaster::default());
    let same = Arrival {
        before: Before::Same(saved),
        folded: true,
        ..change(0.0, -40.0, Some(60.0))
    };
    assert_eq!(same.lower(), None);
    let settled = same.settle(None).unwrap();
    assert_eq!((settled.offset.k_db, settled.row), (12.0, None));
    let other = Arrival {
        before: Before::Changed(saved),
        ..same
    };
    assert_eq!(other.settle(None).unwrap().offset.k_db, 27.0);
}

// covers: S506
#[test]
fn settings_read_after_a_move_of_the_users_play_the_others_at_the_lower_of_both() {
    let master = |k_db: f64, gain_db: f64| SavedMaster {
        offset: offset(k_db, -20.0),
        db: Some(-40.0),
        position: 0.2,
        ..kept(gain_db)
    };
    let heard = master(-3.0, -43.0);
    for (file, lower) in [
        (master(15.0, -5.0), heard),
        (master(-6.0, -46.0), master(-6.0, -46.0)),
        (master(15.0, f64::NEG_INFINITY), heard),
    ] {
        assert_eq!(file.no_louder_than(heard), lower);
    }
    // Both at full level: the lower offset turns them down first.
    let top = |k_db: f64| SavedMaster {
        db: Some(-5.0),
        position: 0.8,
        ..master(k_db, 0.0)
    };
    assert_eq!(top(15.0).no_louder_than(top(10.0)), top(10.0));
    assert_eq!(top(10.0).no_louder_than(top(15.0)), top(10.0));
    // As loud under both but for rounding, the file's own line stays (S500).
    let file = SavedMaster {
        offset: offset(-6.0, -2.0),
        ..master(-6.0, -46.0)
    };
    let rounded = master(-6.0 - 1e-9, -46.0);
    assert_eq!(file.no_louder_than(rounded).offset, file.offset);
    // A silence stays the file's only while the user's moves left it.
    for (file, now) in [(true, false), (false, true), (true, true)] {
        let silent = |silent: bool| SavedMaster { silent, ..heard };
        let read = silent(file).no_louder_than(silent(now));
        assert_eq!(read.silent, file && now);
    }
}

/// Found where it was left, it keeps the others silent, and they come back at
/// its level; one nobody moved leaves their gain, above the ceiling too.
// covers: S506
#[test]
fn an_output_turned_down_while_the_others_are_silent_leaves_them_no_louder() {
    for (db, had, fell_db, gain) in [
        (-40.0, -13.0, 0.0, -28.0),
        (-20.0, -13.0, 0.0, -13.0),
        (-20.0, -13.0, -5.0, -18.0),
        (-12.0, 4.0, 0.0, 4.0),
    ] {
        let saved = SavedMaster {
            offset: offset(12.0, -30.0),
            db: Some(db),
            silent: true,
            ..kept(had)
        };
        let same = Arrival {
            before: Before::Same(saved),
            folded: true,
            fell_db,
            ..change(0.0, db, Some(60.0))
        };
        let settled = same.settle(None).unwrap();
        assert!(settled.held);
        assert_eq!(settled.saved.gain_db, gain);
    }
}

// covers: S500, S494
#[test]
fn past_the_ceiling_and_back_restores_every_gain_exactly() {
    let line = offset(19.13, -53.25);
    let gains = |db: f64| system(db, line).gains();
    let up: Vec<MasterGains> = levels().into_iter().map(gains).collect();
    let mut down: Vec<MasterGains> = levels().into_iter().rev().map(gains).collect();
    down.reverse();
    assert_eq!(up, down);
    assert!(up.iter().all(|gains| gains.others <= 1.0));
    assert_eq!(up.last().unwrap().others, 1.0);
    assert!(up.iter().all(|gains| gains.default_output == 1.0));
}

// covers: S505, S504, S498, S493
#[test]
fn the_model_follows_the_readable_volume_and_the_stand_in() {
    assert_eq!(model(true, true), MasterModel::SystemVolume);
    assert_eq!(model(true, false), MasterModel::SystemVolume);
    assert_eq!(model(false, true), MasterModel::StandInGain);
    assert_eq!(model(false, false), MasterModel::InAppMaster);
}

/// The master at `position`, 0 to 1, as a gain; the dB and the offset don't
/// count in these models.
fn gain_master(model: MasterModel, position: f64) -> Master {
    Master {
        model,
        level: Level {
            position,
            db: -99.0,
        },
        ..system(0.0, offset(10.0, -5.0))
    }
}

// covers: S505, S506
#[test]
fn a_change_to_an_unreadable_output_and_back_moves_no_speaker() {
    let start = system(-30.0, offset(10.0, -40.0)).saved(SavedMaster::default());
    for model in [MasterModel::StandInGain, MasterModel::InAppMaster] {
        let gain = gain_master(model, master_for_gain(start.gain_db) / 100.0);
        assert!(near(others_db(gain), -20.0, 1e-9));
        assert_eq!(gain.gains().default_output, gain.gains().others);
        let back = Arrival {
            before: Before::Changed(gain.saved(start)),
            ..change(0.0, -5.0, None)
        };
        let line = back.settle(None).unwrap().offset;
        assert!(near(others_db(system(-5.0, line)), -20.0, 1e-9));
    }
    assert_eq!(master_for_gain(6.0), 100.0);
}

// covers: S505
#[test]
fn a_stand_in_muted_or_at_0_silences_every_speaker() {
    let silence = MasterGains::default();
    let muted = Master {
        muted: true,
        ..gain_master(MasterModel::StandInGain, 0.5)
    };
    assert_eq!(muted.gains(), silence);
    for model in [MasterModel::StandInGain, MasterModel::InAppMaster] {
        assert_eq!(gain_master(model, 0.0).gains(), silence);
    }
}

// covers: S503
#[test]
fn a_fresh_install_starts_at_row_100_and_no_offset() {
    let fresh = Arrival {
        before: Before::FreshInstall,
        ..change(0.0, -20.0, Some(60.0))
    };
    assert_eq!(fresh.lower(), None);
    let settled = fresh.settle(None).unwrap();
    assert_eq!(settled.offset, Offset::default());
    assert_eq!((settled.row, settled.held), (Some(100.0), false));
    assert_eq!(settled.notice, Notice::None);
}

// covers: S503
#[test]
fn a_new_speaker_starts_as_loud_as_row_60_at_full() {
    assert_eq!(first_network_row(0.0), 60.0);
    assert_eq!(first_local_row(0.0), 60.0);
    for gain in [-3.0, -9.0, -11.9] {
        let wire = -30.0 + 0.3 * first_network_row(gain);
        assert!(near(wire + gain, -12.0, 1e-9));
        let local = position_db(first_local_row(gain));
        assert!(near(local + gain, position_db(60.0), 1e-9));
    }
    assert_eq!(first_network_row(-12.5), 100.0);
    assert_eq!(first_local_row(-13.5), 100.0);
    assert_eq!(first_network_row(f64::NEG_INFINITY), 100.0);
}

const NOW: Duration = Duration::from_secs(9);

fn slider(volume: f64, muted: bool) -> DeviceVolume {
    DeviceVolume {
        volume: Some(volume),
        muted: Some(muted),
    }
}

// covers: S496
#[test]
fn each_move_of_the_stand_in_is_copied_once_and_our_own_write_never() {
    let start = slider(0.7, false);
    let mut windows = Mirror::default();
    assert_eq!(windows.seen(start, true, NOW), None);
    let mut linux = Mirror::default();
    linux.wrote(start, NOW);
    assert_eq!(linux.seen(start, false, NOW), None);
    for percent in 1..=50 {
        let seen = slider(f64::from(percent) / 100.0, false);
        assert_eq!(windows.seen(seen, false, NOW), Some(seen));
        assert_eq!(linux.seen(seen, false, NOW), Some(seen));
    }
    // Back to the value AudioSync once wrote: the user's move now.
    assert_eq!(linux.seen(start, false, NOW), Some(start));
    // Only the mute moved.
    linux.wrote(start, NOW);
    let muted = slider(0.7, true);
    assert_eq!(linux.seen(muted, false, NOW), Some(muted));
}

// covers: S496
#[test]
fn our_write_between_two_user_moves_is_the_only_one_not_copied() {
    let first = slider(0.3, false);
    let ours = slider(0.5, false);
    let second = slider(0.6, false);
    let mut mirror = Mirror::default();
    assert_eq!(mirror.seen(first, false, NOW), Some(first));
    mirror.wrote(ours, NOW);
    assert_eq!(mirror.seen(ours, false, NOW), None);
    assert_eq!(mirror.seen(second, false, NOW), Some(second));
    assert_eq!(mirror.seen(ours, false, NOW), Some(ours));
}

// covers: S496
#[test]
fn a_write_that_shows_after_the_next_one_is_still_ours() {
    let [first, second, third] = [0.3, 0.4, 0.5].map(|position| slider(position, false));
    let mut mirror = Mirror::default();
    for ours in [first, second, third] {
        mirror.wrote(ours, NOW);
    }
    for ours in [first, third, third] {
        assert_eq!(mirror.seen(ours, false, NOW), None);
    }
    assert_eq!(mirror.seen(second, false, NOW), Some(second));
    assert_eq!(mirror.seen(third, false, NOW), Some(third));
}

// covers: S496
#[test]
fn a_value_written_twice_is_ours_each_time_it_shows() {
    let [once, twice] = [0.3, 0.4].map(|position| slider(position, false));
    for rounds in [false, true] {
        let mut mirror = Mirror::default();
        for ours in [twice, once, twice] {
            mirror.wrote(ours, NOW);
        }
        for ours in [twice, once, twice] {
            if rounds {
                assert!(mirror.echoes(ours, NOW));
            } else {
                assert_eq!(mirror.seen(ours, false, NOW), None);
            }
        }
        assert_eq!(mirror.seen(once, false, NOW), Some(once));
    }
}

// covers: S496
#[test]
fn a_level_from_before_our_writes_forgets_none_of_them() {
    let [shown, first, second] = [0.33, 0.5, 0.3].map(|position| slider(position, false));
    let mut mirror = Mirror::default();
    mirror.wrote(first, NOW);
    mirror.still_reads(shown, NOW);
    mirror.wrote(second, NOW);
    assert!(mirror.echoes(shown, NOW));
    for ours in [shown, first, second] {
        assert_eq!(mirror.seen(ours, false, NOW), None);
    }
    assert_eq!(mirror.seen(shown, false, NOW), Some(shown));
}

// covers: S496
#[test]
fn a_write_that_never_showed_takes_no_later_move_of_the_user() {
    let ours = slider(0.5, false);
    let mut mirror = Mirror::default();
    mirror.wrote(ours, NOW);
    let later = NOW + LATE_WRITE + Duration::from_millis(1);
    assert!(!mirror.echoes(ours, later));
    assert_eq!(mirror.seen(ours, false, later), Some(ours));
}

// covers: S496
#[test]
fn a_write_the_device_rounds_is_still_an_echo() {
    let mut mirror = Mirror::default();
    mirror.wrote(slider(0.5, false), NOW);
    assert!(mirror.echoes(slider(0.508, false), NOW));
    assert!(!mirror.echoes(slider(0.508, true), NOW));
    mirror.wrote(slider(0.0, false), NOW);
    assert!(
        !mirror.echoes(slider(0.02, false), NOW),
        "the user's first step up"
    );
    mirror.wrote(slider(0.5, false), NOW);
    assert!(!mirror.echoes(slider(0.6, false), NOW));
}

// covers: S500, S505, S506
#[test]
fn a_value_that_is_no_level_is_silence_and_gives_no_offset() {
    for arrival in [
        change(-5.0, f64::NAN, Some(60.0)),
        change(-5.0, f64::NEG_INFINITY, None),
        update(50.0, f64::NAN, Some(60.0)),
    ] {
        assert_eq!(arrival.lower(), None);
        assert_eq!(arrival.settle(None), None);
    }
    for unknown in [f64::NAN, f64::NEG_INFINITY] {
        let settled = change(unknown, -5.0, None).settle(None).unwrap();
        assert_eq!(settled.offset, Offset::default());
    }
    let line = offset(12.0, -30.0);
    assert_eq!(system(f64::NEG_INFINITY, line).gains().others, 0.0);
    assert_eq!(system(f64::NAN, line).gains().others, 0.0);
    assert_eq!(master_for_gain(f64::NAN), 0.0);
    let lost = gain_master(MasterModel::StandInGain, f64::NAN);
    assert_eq!(lost.gains(), MasterGains::default());
}

// covers: S506
#[test]
fn a_linux_move_above_100_percent_while_closed_ends_the_hold() {
    // Linux reads 120 % and 130 % both as slider position 1 (S499).
    let linux = |percent: f64| Level {
        position: 1.0,
        db: 60.0 * (percent / 100.0).log10(),
    };
    let arrival = Arrival {
        before: Before::Changed(SavedMaster {
            silent: true,
            ..kept(-13.0)
        }),
        found: linux(120.0),
        ..change(0.0, 0.0, None)
    };
    let settled = arrival.settle(None).unwrap();
    assert!(settled.held);
    let stopped = Master {
        level: linux(120.0),
        held: true,
        ..system(0.0, settled.offset)
    }
    .saved(settled.saved);
    let moved_while_closed = Arrival {
        before: Before::Same(stopped),
        found: linux(130.0),
        folded: true,
        ..arrival
    };
    assert!(
        !moved_while_closed.settle(None).unwrap().held,
        "120 % to 130 % while AudioSync was closed is a move and ends the silence"
    );
}

// covers: S496
#[test]
fn a_long_linux_drag_whose_events_lag_never_takes_its_own_write_for_the_users() {
    // An in-app drag at 60 frames a second; each frame notes the reading the
    // stand-in still shows and the new write, as the host's note_write does.
    let frame = Duration::from_micros(16_667);
    let shown = slider(0.30, false);
    let mut mirror = Mirror::default();
    let mut writes = Vec::new();
    for n in 1..=20u32 {
        let now = NOW + frame * n;
        let written = slider(0.30 + f64::from(n) / 100.0, false);
        mirror.still_reads(shown, now);
        mirror.wrote(written, now);
        writes.push((written, now));
    }
    // The first write's event comes 0.34 s later, inside LATE_WRITE.
    let (first, first_at) = writes[0];
    let event = NOW + Duration::from_millis(340);
    assert!(event.saturating_sub(first_at) < LATE_WRITE);
    assert_eq!(
        mirror.seen(first, false, event),
        None,
        "AudioSync's own write 0.32 s ago is copied back to the speaker as the user's"
    );
}

// covers: S516
#[test]
fn a_presets_row_rises_by_what_the_fold_took_out_of_its_outputs_volume() {
    let arrival = update(50.0, -10.0, Some(60.0));
    let read_back = at(driver_rounds(target(arrival)));
    for row in [0.0, 5.0, 30.0, 45.0, 60.0] {
        let before = -10.0 + position_db(50.0) + position_db(row);
        let now = read_back.db + position_db(arrival.preset_row(row, Some(read_back)));
        let same = row == 0.0 || now > before - 1.0;
        assert!(now <= before + 1e-6 && same, "{row}: {now}, not {before}");
    }
    let exact = Some(at(target(arrival)));
    assert_eq!(arrival.preset_row(60.0, exact), 100.0);
    assert!(near(arrival.preset_row(30.0, exact), 50.0, 1e-9));
    assert_eq!(arrival.preset_row(80.0, exact), 100.0, "the slider's end");
    let unread = Level {
        position: 0.5,
        db: f64::NEG_INFINITY,
    };
    assert_eq!(arrival.preset_row(30.0, Some(unread)), 30.0);
    assert!(arrival.preset_row(30.0, None) <= 30.0, "nothing written");
    assert!(!arrival.loses_the_old_master(Some(read_back)));
    let found_at_0 = Arrival {
        found: ZERO,
        ..arrival
    };
    for silent in [found_at_0, update(0.0, -10.0, Some(80.0))] {
        assert_eq!(silent.settle(Some(ZERO)).unwrap().row, Some(100.0));
        assert_eq!(silent.preset_row(30.0, Some(ZERO)), 30.0);
        assert!(!silent.loses_the_old_master(Some(ZERO)));
    }
    // Refused, with no row to fold or on another output, it plays on.
    let moved = Arrival {
        before: Before::Changed(SavedMaster {
            gain_db: f64::NEG_INFINITY,
            ..SavedMaster::default()
        }),
        ..arrival
    };
    for loud in [
        update(0.0, -10.0, Some(80.0)),
        update(0.0, -10.0, None),
        moved,
    ] {
        assert!(loud.loses_the_old_master(None));
    }
    assert!(!change(-5.0, -10.0, None).loses_the_old_master(None));
    let folded = Arrival {
        folded: true,
        ..arrival
    };
    assert_eq!(folded.preset_row(30.0, None), 30.0);
}

// covers: S502, S516
#[test]
fn a_row_set_before_the_fold_shows_moves_by_what_the_volume_moved() {
    let arrival = update(50.0, -10.0, Some(80.0));
    let found = arrival.found;
    let shown = at(target(arrival));
    let given = arrival.settle(Some(found)).unwrap().row.unwrap();
    assert_eq!(arrival.moved_row(given, found, shown), 100.0, "as given");
    assert_eq!(arrival.moved_row(100.0, shown, found), given);
    let heard = |row: f64, level: Level| level.db + position_db(row);
    for row in [1.0, 10.0, 25.0, 38.0] {
        let moved = arrival.moved_row(row, found, shown);
        let (before, now) = (heard(row, found), heard(moved, shown));
        assert!(near(now, before, 1e-9), "{row}: {now}, not {before}");
        assert!(near(arrival.moved_row(moved, shown, found), row, 1e-9));
        assert_eq!(arrival.moved_row(row, found, found), row);
    }
    assert_eq!(arrival.moved_row(60.0, found, shown), 100.0, "the end");
    assert_eq!(arrival.moved_row(0.0, found, shown), 0.0);
    let unread = Level {
        position: 0.5,
        db: f64::NEG_INFINITY,
    };
    for level in [ZERO, unread] {
        assert_eq!(arrival.moved_row(10.0, found, level), 10.0);
        assert_eq!(arrival.moved_row(10.0, level, found), 10.0);
    }
}

// covers: S516
#[test]
fn the_master_for_older_versions_is_where_the_others_are_heard_now() {
    let settled = update(50.0, -10.0, Some(100.0)).settle(None).unwrap();
    let now = |db: f64| Master {
        model: MasterModel::SystemVolume,
        level: at(db),
        offset: Offset::default(),
        muted: false,
        held: false,
    };
    let older = |now| master_for_older(settled.saved, now, true);
    assert!(near(older(now(-10.0)), 50.0, 1e-9));
    for db in [-40.0, -20.0, -5.0, 0.0] {
        let live = Master {
            offset: settled.offset,
            ..now(db)
        };
        let heard = 20.0 * live.gains().others.log10();
        let there = position_db(older(now(db)));
        assert!(near(there, heard, 1e-9), "{db}: {there}, not {heard}");
    }
    for silent in [
        Master {
            muted: true,
            ..now(-10.0)
        },
        Master {
            held: true,
            ..now(-10.0)
        },
        Master {
            level: ZERO,
            ..now(-10.0)
        },
    ] {
        assert_eq!(older(silent), 0.0, "{silent:?}");
    }
    // Another output is the default: they keep the gain they had.
    let elsewhere = |last, now| master_for_older(last, now, false);
    assert!(near(elsewhere(settled.saved, now(-1.0)), 50.0, 1e-9));
    let silent = SavedMaster {
        silent: true,
        ..settled.saved
    };
    let muted = Master {
        muted: true,
        ..now(-1.0)
    };
    assert_eq!(elsewhere(silent, now(-1.0)), 0.0);
    assert_eq!(elsewhere(settled.saved, muted), 0.0);
    assert_eq!(elsewhere(SavedMaster::default(), now(-1.0)), 0.0);
    // One without a volume: never above what the settings had.
    for (in_app, kept) in [(20.0, 20.0), (90.0, 50.0), (0.0, 0.0)] {
        let unreadable = Master {
            model: MasterModel::InAppMaster,
            level: Level {
                position: in_app / 100.0,
                db: position_db(in_app),
            },
            ..now(-1.0)
        };
        assert!(near(elsewhere(settled.saved, unreadable), kept, 1e-9));
    }
}

// covers: S516
#[test]
fn a_master_changed_in_an_older_version_is_folded_again_and_never_upwards() {
    let at_30 = kept(position_db(30.0));
    for same in [30.0, 30.000000000000004] {
        assert_eq!(master_after_older(30.0, same, at_30), None);
    }
    assert_eq!(master_after_older(30.0, 10.0, at_30), Some(10.0));
    let raised = master_after_older(30.0, 100.0, at_30).unwrap();
    assert!(near(raised, 30.0, 1e-9), "{raised}");
    // The system volume moved after the last session, and 30 is from then.
    for moved in [kept(position_db(80.0)), kept(position_db(10.0))] {
        assert_eq!(others_position(30.0, moved), 30.0);
        assert_eq!(master_after_older(30.0, 50.0, moved), Some(30.0));
    }
    let muted_since = others_position(0.0, at_30);
    assert!(near(muted_since, 30.0, 1e-9), "{muted_since}");
    // At position 0, or with no level known, the others come in at the slider's own.
    let silent = SavedMaster {
        silent: true,
        ..at_30
    };
    for unknown in [silent, kept(f64::NEG_INFINITY)] {
        assert_eq!(others_position(30.0, unknown), 100.0);
        assert_eq!(master_after_older(30.0, 50.0, unknown), Some(50.0));
    }
}
