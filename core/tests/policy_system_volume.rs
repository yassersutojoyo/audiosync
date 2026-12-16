//! The master as the default output's system volume (S493 to S507): the fold
//! at the first start, the other speakers' gains, default changes and the
//! mirror.

use audiosync_core::policy::device_volume::DeviceVolume;
use audiosync_core::policy::system_volume::*;

/// A Windows output whose driver rounds to its 0.75 dB steps.
const STEP: f64 = 0.75;
const LOWEST: f64 = -65.25;

fn driver_rounds(db: f64) -> f64 {
    ((db - LOWEST) / STEP).round().max(0.0) * STEP + LOWEST
}

fn near(a: f64, b: f64, within: f64) -> bool {
    (a - b).abs() <= within
}

fn arrival(gain_db: f64, found_db: f64, row: Option<f64>) -> Arrival {
    Arrival {
        before: Before::Gain(gain_db),
        found_db,
        folded: false,
        row,
        played_direct: false,
    }
}

fn system(level_db: f64, k_db: f64) -> Master {
    Master {
        model: MasterModel::SystemVolume,
        level_db,
        k_db,
        muted: false,
    }
}

fn others_db(master: Master) -> f64 {
    20.0 * master.gains().others.log10()
}

/// Writes the fold as a Windows host does and gives the level and the result.
fn fold(arrival: Arrival) -> (f64, Settled) {
    let Some(target) = arrival.lower_to_db() else {
        return (arrival.found_db, arrival.settle(None).unwrap());
    };
    let mut level = driver_rounds(target);
    if let Some(lower) = fold_step_down(target, level, STEP, LOWEST) {
        level = driver_rounds(lower);
    }
    (level, arrival.settle(Some(level)).unwrap())
}

// covers: S502, S507
#[test]
fn the_first_start_after_the_update_keeps_every_level() {
    // The old master, the level after the fold, K.
    for (master, level, k) in [(27.0, -53.25, 19.13), (100.0, -18.75, 18.75)] {
        let old = position_db(master);
        let (got, settled) = fold(arrival(old, -5.33, Some(60.0)));
        assert_eq!(got, level);
        assert!(near(settled.k_db, k, 0.005), "{}", settled.k_db);
        assert_eq!(settled.row, Some(100.0));
        assert!(settled.notice);
        assert!(near(others_db(system(got, settled.k_db)), old, 1e-9));
        // The output itself: at most a driver step quieter, never louder.
        let before = -5.33 + old + position_db(60.0);
        assert!(got <= before && got > before - STEP);
        let ten_down = others_db(system(got - 10.0, settled.k_db));
        assert!(near(ten_down, old - 10.0, 1e-9));
        let ten_up = others_db(system(got + 10.0, settled.k_db));
        assert!(near(ten_up, (old + 10.0).min(0.0), 1e-9));
    }
}

// covers: S502
#[test]
fn a_linux_fold_rounds_the_slider_down_to_a_percent() {
    for (master, slider, k) in [(27.0, 0.11, 23.40), (100.0, 0.42, 22.61)] {
        let arrival = arrival(position_db(master), position_db(70.0), Some(60.0));
        let got = slider_at_or_below(arrival.lower_to_db().unwrap());
        assert_eq!(got, slider);
        let settled = arrival.settle(Some(position_db(got * 100.0))).unwrap();
        assert!(near(settled.k_db, k, 0.005), "{}", settled.k_db);
    }
    assert_eq!(slider_at_or_below(f64::NEG_INFINITY), 0.01);
}

// covers: S502, S507
#[test]
fn what_the_output_cannot_go_down_to_stays_on_its_row() {
    let target = -60.0 + position_db(60.0);
    let (level, settled) = fold(arrival(0.0, -60.0, Some(60.0)));
    assert_eq!(level, LOWEST);
    let row = settled.row.unwrap();
    assert_eq!(row, row.floor());
    assert!(level + position_db(row) <= target);
    assert!(level + position_db(row + 1.0) > target);
    assert_eq!(settled.k_db, -LOWEST);

    // A device that refuses the write: the whole fold stays on the row.
    let refused = arrival(0.0, -5.0, Some(60.0)).settle(Some(-5.0)).unwrap();
    assert_eq!(refused.row, Some(60.0));
    assert!(!refused.notice);
}

// covers: S502, S507
#[test]
fn nothing_to_fold_writes_nothing() {
    let full = arrival(0.0, -5.33, Some(100.0));
    assert_eq!(full.lower_to_db(), None);
    let settled = full.settle(None).unwrap();
    assert_eq!((settled.k_db, settled.notice), (5.33, false));

    // Already folded, or heard direct so far: K alone.
    let folded = Arrival {
        folded: true,
        ..arrival(-20.0, -5.0, Some(60.0))
    };
    let direct = Arrival {
        played_direct: true,
        ..arrival(-20.0, -5.0, Some(60.0))
    };
    for arrival in [folded, direct] {
        assert_eq!(arrival.lower_to_db(), None);
        let settled = arrival.settle(None).unwrap();
        assert_eq!((settled.k_db, settled.row), (-15.0, None));
        assert!(!settled.notice);
    }
}

// covers: S506, S502, S507
#[test]
fn headphones_met_for_the_first_time_are_never_written() {
    let met = arrival(-12.0, -30.0, None);
    assert_eq!(met.lower_to_db(), None);
    let settled = met.settle(None).unwrap();
    assert_eq!((settled.k_db, settled.row), (18.0, Some(100.0)));
    assert!(!settled.notice);
}

// covers: S506
#[test]
fn a_default_change_between_outputs_15_db_apart_moves_no_other_speaker() {
    let mut master = system(-25.0, 12.0);
    for level in [-10.0, -25.0, -10.0] {
        let before = others_db(master);
        let arrival = Arrival {
            before: master.saved().before(false),
            folded: true,
            ..arrival(0.0, level, Some(100.0))
        };
        master = system(level, arrival.settle(None).unwrap().k_db);
        assert!(near(others_db(master), before, 0.5));
    }
}

// covers: S506, S500
#[test]
fn a_muted_old_or_new_default_changes_no_offset() {
    let heard = system(-25.0, 12.0);
    let muted = Master {
        muted: true,
        ..heard
    };
    assert_eq!(muted.gains().others, 0.0);
    assert_eq!(muted.gains().default_output, 1.0);
    assert_eq!(muted.saved(), heard.saved());
    // Unmuting is the same master without the flag.
    let unmuted = Master {
        muted: false,
        ..muted
    };
    assert_eq!(unmuted.gains(), heard.gains());
}

// covers: S506
#[test]
fn between_sessions_the_same_output_keeps_k_and_another_takes_the_last_gain() {
    let saved = system(-25.0, 12.0).saved();
    let same = Arrival {
        before: saved.before(true),
        folded: true,
        ..arrival(0.0, -40.0, Some(60.0))
    };
    assert_eq!(same.lower_to_db(), None);
    let settled = same.settle(None).unwrap();
    assert_eq!((settled.k_db, settled.row), (12.0, None));
    let other = Arrival {
        before: saved.before(false),
        ..same
    };
    assert_eq!(other.settle(None).unwrap().k_db, 27.0);
}

// covers: S500, S494
#[test]
fn past_the_ceiling_and_back_restores_every_gain_exactly() {
    let k = 19.13;
    let levels: Vec<f64> = (0..=87).map(|n| LOWEST + STEP * f64::from(n)).collect();
    let up: Vec<MasterGains> = levels.iter().map(|&db| system(db, k).gains()).collect();
    let mut down: Vec<MasterGains> = levels
        .iter()
        .rev()
        .map(|&db| system(db, k).gains())
        .collect();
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

// covers: S505, S506
#[test]
fn a_change_to_an_unreadable_output_and_back_moves_no_speaker() {
    let start = system(-30.0, 10.0);
    for model in [MasterModel::StandInGain, MasterModel::InAppMaster] {
        let position = master_for_gain(start.gain_db());
        let gain = Master {
            model,
            level_db: position_db(position),
            // Left over; these models have no K.
            k_db: 10.0,
            muted: false,
        };
        assert!(near(others_db(gain), -20.0, 1e-9));
        assert_eq!(gain.gains().default_output, gain.gains().others);
        let back = Arrival {
            before: gain.saved().before(false),
            folded: true,
            ..arrival(0.0, -5.0, None)
        };
        let k = back.settle(None).unwrap().k_db;
        assert!(near(others_db(system(-5.0, k)), -20.0, 1e-9));
    }
    assert_eq!(master_for_gain(6.0), 100.0);
}

// covers: S503
#[test]
fn a_fresh_install_starts_at_row_100_and_no_offset() {
    let fresh = Arrival {
        before: Before::FreshInstall,
        ..arrival(0.0, -20.0, Some(60.0))
    };
    assert_eq!(fresh.lower_to_db(), None);
    assert_eq!(
        fresh.settle(None),
        Some(Settled {
            k_db: 0.0,
            row: Some(100.0),
            notice: false
        })
    );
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
    // Windows marks its own writes, Linux knows the value it wrote.
    assert_eq!(mirror(start, true, None), None);
    assert_eq!(mirror(start, false, Some(start)), None);
    for percent in 1..=50 {
        let seen = slider(f64::from(percent) / 100.0, false);
        assert_eq!(mirror(seen, false, None), Some(seen));
        assert_eq!(mirror(seen, false, Some(start)), Some(seen));
    }
    // Only the mute moved.
    let muted = slider(0.7, true);
    assert_eq!(mirror(muted, false, Some(start)), Some(muted));
}

// covers: S506
#[test]
fn silence_gives_no_offset() {
    for arrival in [
        arrival(f64::NEG_INFINITY, -5.0, Some(60.0)),
        arrival(-5.0, f64::NEG_INFINITY, None),
        arrival(f64::NAN, -5.0, Some(60.0)),
    ] {
        assert_eq!(arrival.lower_to_db(), None);
        assert_eq!(arrival.settle(None), None);
    }
    assert_eq!(system(f64::NEG_INFINITY, 12.0).gains().others, 0.0);
    assert_eq!(system(f64::NAN, 12.0).gains().others, 0.0);
}

// covers: S502
#[test]
fn an_output_at_row_0_is_left_as_it_is() {
    let silent = arrival(position_db(50.0), -5.0, Some(0.0));
    assert_eq!(silent.lower_to_db(), None);
    let settled = silent.settle(None).unwrap();
    assert_eq!(settled.row, None);
    assert!(near(settled.k_db, position_db(50.0) + 5.0, 1e-9));
}

// covers: S502
#[test]
fn a_float32_read_back_at_the_target_leaves_row_100() {
    let folding = arrival(0.0, -5.0, Some(60.0));
    let target = folding.lower_to_db().unwrap();
    let settled = folding.settle(Some(target + 2e-6)).unwrap();
    assert_eq!(settled.row, Some(100.0));
    assert_eq!(fold_step_down(target, target + 2e-6, STEP, LOWEST), None);
}

// covers: S505
#[test]
fn a_gain_that_is_not_a_number_is_silence() {
    assert_eq!(master_for_gain(f64::NAN), 0.0);
}

// covers: S502
#[test]
fn a_linux_slider_under_a_percent_is_never_raised() {
    let found = 0.005;
    assert!(slider_at_or_below(position_db(0.3)) <= found);
}

// covers: S502
#[test]
fn an_output_that_only_played_direct_gets_row_100() {
    let direct = Arrival {
        played_direct: true,
        ..arrival(-20.0, -5.0, Some(60.0))
    };
    assert_eq!(direct.settle(None).unwrap().row, Some(100.0));
}

// covers: S500
#[test]
fn a_default_change_that_leaves_the_others_low_still_reaches_0_db_at_the_top() {
    let k = arrival(-60.0, -5.0, None).settle(None).unwrap().k_db;
    assert!(near(others_db(system(0.0, k)), 0.0, 1e-9));
}
