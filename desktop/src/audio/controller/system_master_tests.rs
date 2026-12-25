//! The master as the default output's system volume, over the mock driver
//! and the default-output fakes.

use audiosync_core::policy::system_volume::{
    LATE_WRITE, Level, Master, MasterModel, Offset, follower_row, master_for_gain, position_db,
};
use audiosync_core::volume::gain_for_position;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::audio::airplay::tests::{Call, FakeAirPlay, OPEN_TXT, device, id_of};
use crate::audio::backend::{AudioBackend, BackendError, BackendEvent, OutputKind, SourceId};
use crate::audio::cast::tests::{FakeCast, KITCHEN as TV};
use crate::audio::controller::Driver;
use crate::audio::default_output::Role;
use crate::audio::default_output::tests::{CABLE, Calls, Fake, SPEAKERS, Shared, Store};
use crate::audio::local_volume::LocalVolumes;
use crate::audio::mock::{MockBackend, VolumeWrite};
use crate::audio::outputs::{DeviceTraits, form_factor};
use crate::audio::system_master::{
    MasterNotice, MasterSilence, RowFold, StoredFollower, StoredMaster,
};
use crate::audio::test_cells::SyncRefCell;

const DESK: &str = "desk";
const HEADSET: &str = "{0.0.0.00000000}.headset";
const THIRD: &str = "{0.0.0.00000000}.third";

/// Speakers (the default), a desk output and the silent cable, each output
/// on at row 60.
fn backend(untagged: bool) -> MockBackend {
    restored(MockBackend::empty(), untagged)
}

/// The same after the update, with the old master `master` as the settings
/// file had it.
fn updated(master: f64) -> MockBackend {
    let mut backend = MockBackend::empty();
    backend.set_stored_master(None);
    backend.set_master_volume(master);
    restored(backend, false)
}

fn restored(mut backend: MockBackend, untagged: bool) -> MockBackend {
    backend.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
    backend.connect_output(DESK, "Desk");
    backend.connect_output_as(CABLE, "Cable", OutputKind::Virtual);
    backend.read_decibels(untagged);
    backend.set_default_output(SPEAKERS);
    backend.set_output_level(SPEAKERS, 0.7);
    backend.set_output_level(CABLE, 0.33);
    backend.set_output_enabled(SPEAKERS, true).unwrap();
    backend.set_output_enabled(DESK, true).unwrap();
    backend.list_outputs().unwrap();
    backend
}

fn with_stand_in(backend: &mut MockBackend) -> (Shared<Fake>, Shared<Store>) {
    let calls = Calls::default();
    let fake = Shared(Arc::new(SyncRefCell::new(Fake::new(&calls))));
    let store = Shared(Arc::new(SyncRefCell::new(Store::new(&calls))));
    backend.set_default_switch(Box::new(fake.clone()), Box::new(store.clone()));
    (fake, store)
}

/// A fresh install's master, so every offset is 0.
fn started() -> (MockBackend, Shared<Fake>, Shared<Store>) {
    let mut backend = backend(false);
    let (fake, store) = with_stand_in(&mut backend);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    (backend, fake, store)
}

/// Has the next polls look at the default output at once rather than after
/// [`super::ROUTING_INTERVAL`].
fn follow_default(backend: &mut MockBackend) {
    for _ in 0..2 {
        backend.default_checked = None;
        backend.system_master.check_soon();
        backend.poll();
    }
}

fn level(backend: &mut MockBackend, id: &str) -> f64 {
    f64::from(volume(backend, id).0)
}

fn volume(backend: &mut MockBackend, id: &str) -> (f32, bool) {
    use crate::audio::controller::Driver;
    let volume = backend.driver_mut().endpoint_volume(id).unwrap();
    (volume.level, volume.muted)
}

fn gain_db(backend: &MockBackend, id: &str) -> f64 {
    20.0 * f64::from(gain_of(backend, id).unwrap()).log10()
}

fn gain_of(backend: &MockBackend, id: &str) -> Option<f32> {
    Some(backend.session.as_ref()?.outputs.get(id)?.gain.get())
}

/// What a listener hears of AudioSync's stream on output `id` in dB.
fn stream_db(backend: &mut MockBackend, id: &str) -> f64 {
    let own = match backend.driver_mut().endpoint_volume(id) {
        Ok(volume) if volume.muted => f64::NEG_INFINITY,
        Ok(volume) => position_db(f64::from(volume.level) * 100.0),
        Err(_) => 0.0,
    };
    gain_of(backend, id).map_or(f64::NEG_INFINITY, |gain| {
        own + 20.0 * f64::from(gain).log10()
    })
}

/// What another speaker at `row` gets with `others` dB from the master.
fn row_db(row: f64, others: f64) -> f64 {
    20.0 * gain_for_position(row).log10() + others
}

fn near(a: f64, b: f64) {
    assert!((a - b).abs() < 0.02, "{a} and {b}");
}

// covers: S493, S495
#[test]
fn a_start_puts_the_speakers_slider_on_the_stand_in_and_leaves_the_speaker_alone() {
    let (mut backend, fake, store) = started();
    assert_eq!(fake.0.borrow().console.as_deref(), Some(CABLE));
    near(level(&mut backend, CABLE), 0.7);
    near(level(&mut backend, SPEAKERS), 0.7);
    near(backend.master_volume(), 70.0);
    let found = store.0.borrow().record.clone().unwrap().stand_in.unwrap();
    near(found.level, 0.33);
    assert!(!found.muted);
}

// covers: S494, S500
#[test]
fn the_default_output_gets_no_gain_and_the_others_get_its_decibels() {
    let (mut backend, ..) = started();
    near(gain_db(&backend, SPEAKERS), 0.0);
    near(gain_db(&backend, DESK), row_db(60.0, position_db(70.0)));
    backend.set_master_volume(40.0);
    near(gain_db(&backend, SPEAKERS), 0.0);
    near(gain_db(&backend, DESK), row_db(60.0, position_db(40.0)));
    assert_eq!(backend.master_view().others_under_db, Some(24));
    near(level(&mut backend, CABLE), 0.4);
    near(level(&mut backend, SPEAKERS), 0.4);
}

// covers: S496, S501
#[test]
fn a_move_of_the_stand_in_reaches_the_speaker_and_the_others_without_a_poll() {
    for untagged in [false, true] {
        let mut backend = backend(untagged);
        let _fakes = with_stand_in(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        let count = |backend: &MockBackend, output: &str| {
            let writes = backend.volume_record().writes();
            let levels = writes
                .iter()
                .filter(|write| matches!(write, VolumeWrite::Level { id, .. } if id == output));
            levels.count()
        };
        let before = (count(&backend, SPEAKERS), count(&backend, CABLE));
        for percent in 1..=50_u8 {
            backend.set_output_level(CABLE, f32::from(percent) / 100.0);
            backend.follow_volumes();
            near(level(&mut backend, SPEAKERS), f64::from(percent) / 100.0);
            near(backend.master_volume(), f64::from(percent));
            near(
                gain_db(&backend, DESK),
                row_db(60.0, position_db(f64::from(percent))),
            );
            // The speaker's own notice brings nothing back.
            backend.follow_volumes();
        }
        assert_eq!(count(&backend, SPEAKERS) - before.0, 50);
        assert_eq!(count(&backend, CABLE) - before.1, 0);
    }
}

// covers: S496, S494
#[test]
fn a_mute_of_the_stand_in_mutes_the_speaker_and_silences_the_others_until_the_unmute() {
    let (mut backend, ..) = started();
    let heard = gain_db(&backend, DESK);
    backend.mute_output(CABLE, true);
    backend.follow_volumes();
    assert!(volume(&mut backend, SPEAKERS).1);
    assert_eq!(gain_of(&backend, DESK), Some(0.0));
    assert_eq!(backend.master_view().silence, MasterSilence::Muted);
    near(backend.master_volume(), 70.0);
    backend.mute_master(false);
    assert!(!volume(&mut backend, SPEAKERS).1);
    assert!(!volume(&mut backend, CABLE).1);
    near(gain_db(&backend, DESK), heard);
    assert_eq!(backend.master_view().silence, MasterSilence::None);
}

// covers: S497, S491
#[test]
fn a_stop_writes_nothing_to_the_speaker_and_gives_the_stand_in_its_level_back() {
    let (mut backend, fake, store) = started();
    backend.set_output_level(CABLE, 0.45);
    backend.follow_volumes();
    let before = backend.volume_record().writes().len();
    backend.stop();
    backend.poll();
    assert_eq!(fake.0.borrow().console.as_deref(), Some(SPEAKERS));
    near(level(&mut backend, SPEAKERS), 0.45);
    near(level(&mut backend, CABLE), 0.33);
    let writes = backend.volume_record().writes().split_off(before);
    assert!(
        writes.iter().all(|write| !matches!(write,
            VolumeWrite::Level { id, .. } | VolumeWrite::Mute { id } | VolumeWrite::Unmute { id }
                if id == SPEAKERS)),
        "{writes:?}"
    );
    assert_eq!(store.0.borrow().record, None);
    near(backend.master_volume(), 45.0);
}

// covers: S496, S497
#[test]
fn the_silent_endpoints_own_level_reaches_no_speaker_once_the_default_has_left_it() {
    let heads_to = |backend: &mut MockBackend, fake: &Shared<Fake>, id: &str| {
        backend.set_default_output(id);
        {
            let mut fake = fake.0.borrow_mut();
            fake.console = Some(id.to_owned());
            fake.multimedia = Some(id.to_owned());
        }
        backend.follow_outputs();
    };
    let mut louder = Vec::new();
    for untagged in [false, true] {
        for way in ["headphones", "third output", "stop", "last speaker off"] {
            for told in ["again by the driver", "of the user's key"] {
                for wait in [0, 20, 50, 85, 200] {
                    let mut backend = backend(untagged);
                    backend.set_output_level(SPEAKERS, 0.3);
                    backend.set_output_level(DESK, 0.4);
                    backend.set_output_level(CABLE, 1.0);
                    let (fake, _store) = with_stand_in(&mut backend);
                    backend.start(&SourceId::WholeSystem).unwrap();
                    backend.poll();
                    near(level(&mut backend, CABLE), 0.3);
                    backend.connect_output(HEADSET, "Headset");
                    backend.set_output_level(HEADSET, 0.5);
                    backend.poll();
                    let real = [SPEAKERS, DESK, HEADSET];
                    let before = real.map(|id| level(&mut backend, id));
                    let writes = backend.volume_record().writes().len();

                    // Pressed as the default leaves, and not read yet.
                    if told == "of the user's key" {
                        backend.set_output_level(CABLE, 0.32);
                    }
                    match way {
                        "headphones" => heads_to(&mut backend, &fake, HEADSET),
                        "third output" => heads_to(&mut backend, &fake, DESK),
                        "stop" => backend.stop(),
                        _ => {
                            for id in [SPEAKERS, DESK] {
                                backend.set_output_enabled(id, false).unwrap();
                            }
                            backend.poll();
                        }
                    }
                    backend.hold_ui_loop(Duration::from_millis(wait));
                    if told == "again by the driver" {
                        let own = volume(&mut backend, CABLE).0;
                        backend.set_output_level(CABLE, own);
                    }
                    backend.follow_volumes();
                    let after = real.map(|id| level(&mut backend, id));
                    backend.poll();
                    let written = backend.volume_record().writes().split_off(writes);
                    let raised = real.iter().zip(before).any(|(id, before)| {
                        written.iter().any(|write| {
                            matches!(write, VolumeWrite::Level { id: to, level }
                                if to == id && f64::from(*level) > before + 0.021)
                        })
                    });
                    if raised {
                        louder.push(format!(
                            "untagged {untagged}, {way}, told {told} after {wait} ms: \
                             {before:?} to {after:?}"
                        ));
                    }
                }
            }
        }
    }
    assert!(louder.is_empty(), "{}\n{}", louder.len(), louder.join("\n"));
}

// covers: S496, S497
#[test]
fn a_level_from_before_the_start_reaches_no_speaker_once_the_default_has_left() {
    let mut backend = backend(true);
    backend.set_output_level(SPEAKERS, 0.3);
    backend.set_output_level(CABLE, 1.0);
    let (fake, _store) = with_stand_in(&mut backend);
    backend.connect_output(HEADSET, "Headset");
    backend.delay_volume_writes();
    backend.start(&SourceId::WholeSystem).unwrap();
    // The stand-in still shows the level found, and says so.
    backend.set_output_level(CABLE, 1.0);
    backend.follow_volumes();
    near(level(&mut backend, SPEAKERS), 0.3);
    backend.set_default_output(HEADSET);
    fake.0.borrow_mut().console = Some(HEADSET.to_owned());
    fake.0.borrow_mut().multimedia = Some(HEADSET.to_owned());
    backend.follow_outputs();
    while backend.apply_late_write() {
        backend.follow_volumes();
    }
    near(level(&mut backend, CABLE), 1.0);
    backend.hold_ui_loop(LATE_WRITE * 2);
    backend.follow_volumes();
    while backend.apply_late_write() {}
    near(level(&mut backend, SPEAKERS), 0.3);
}

// covers: S469, S496
#[test]
fn a_move_of_the_stand_in_reaches_the_speaker_from_the_moment_the_default_is_on_it() {
    let ways = [
        "at the start",
        "after a poll",
        "back from another app's use",
    ];
    for untagged in [false, true] {
        for way in ways {
            let case = format!("untagged {untagged}, {way}");
            let mut backend = backend(untagged);
            let (fake, _store) = with_stand_in(&mut backend);
            backend.start(&SourceId::WholeSystem).unwrap();
            if way != "at the start" {
                backend.poll();
            }
            if way == "back from another app's use" {
                for used in [true, false] {
                    fake.0.borrow_mut().endpoints[2].relayed = used;
                    backend.default_checked = None;
                    backend.poll();
                    assert_eq!(fake.0.borrow().console.as_deref(), Some(SPEAKERS), "{case}");
                }
                backend.default_switch.settled();
                backend.default_checked = None;
                backend.sync_default_output(true);
            }
            assert_eq!(fake.0.borrow().console.as_deref(), Some(CABLE), "{case}");
            for moved in [0.5, 0.8] {
                backend.set_output_level(CABLE, moved);
                backend.follow_volumes();
                let now = level(&mut backend, SPEAKERS);
                assert!((now - f64::from(moved)).abs() < 0.02, "{case}: {now}");
            }
        }
    }
}

// covers: S470, S494, S500
#[test]
fn the_volume_keys_move_the_speakers_where_the_default_is_silent_without_the_switch() {
    for untagged in [false, true] {
        for picked in [true, false] {
            let case = format!("untagged {untagged}, picked by the user {picked}");
            let mut backend = backend(untagged);
            let (fake, _store) = with_stand_in(&mut backend);
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            if picked {
                backend.connect_output(HEADSET, "Headset");
                for id in [HEADSET, CABLE] {
                    backend.set_default_output(id);
                    let mut fake = fake.0.borrow_mut();
                    fake.console = Some(id.to_owned());
                    fake.multimedia = Some(id.to_owned());
                    drop(fake);
                    follow_default(&mut backend);
                }
            } else {
                // Another app uses the cable, and the default won't move back.
                fake.0.borrow_mut().refuse = Some(Role::Console);
                fake.0.borrow_mut().endpoints[2].relayed = true;
                backend.set_default_output(CABLE);
                follow_default(&mut backend);
            }
            assert_eq!(fake.0.borrow().console.as_deref(), Some(CABLE), "{case}");
            assert!(!backend.default_switch.switched(), "{case}");
            let own = level(&mut backend, SPEAKERS);
            let found = level(&mut backend, CABLE) as f32;
            let heard = output_db(&mut backend, SPEAKERS);
            backend.set_output_level(CABLE, found / 2.0);
            backend.follow_volumes();
            let lower = output_db(&mut backend, SPEAKERS);
            assert!(lower < heard - 6.0, "{case}: {heard} to {lower}");
            backend.set_output_level(CABLE, found);
            backend.follow_volumes();
            let again = output_db(&mut backend, SPEAKERS);
            assert!((again - heard).abs() < 0.02, "{case}: {heard} to {again}");
            near(level(&mut backend, SPEAKERS), own);
        }
    }
}

// covers: S469, S497
#[test]
fn the_last_output_on_going_off_or_busy_gives_the_speaker_back_at_the_level_in_force() {
    for busy in [true, false] {
        let (mut backend, fake, store) = started();
        backend.set_output_enabled(SPEAKERS, false).unwrap();
        backend.set_output_level(CABLE, 0.45);
        backend.follow_volumes();
        let heard = gain_db(&backend, DESK);
        let before = backend.volume_record().writes().len();
        if busy {
            backend.fail_output(DESK, Some(BackendError::DeviceBusy));
            backend.end_renderer(DESK);
        } else {
            backend.set_output_enabled(DESK, false).unwrap();
        }
        for _ in 0..10 {
            backend.poll();
        }
        assert_eq!(fake.0.borrow().console.as_deref(), Some(SPEAKERS));
        assert_eq!(store.0.borrow().record, None);
        near(level(&mut backend, SPEAKERS), 0.45);
        near(level(&mut backend, CABLE), 0.33);
        let writes = backend.volume_record().writes().split_off(before);
        assert!(
            writes.iter().all(|write| !matches!(write,
                VolumeWrite::Level { id, level } if id == SPEAKERS && *level > 0.451)),
            "{writes:?}"
        );
        if busy {
            backend.fail_output(DESK, None);
            for _ in 0..10 {
                backend.poll();
            }
            assert_eq!(fake.0.borrow().console.as_deref(), Some(CABLE));
            near(gain_db(&backend, DESK), heard);
        }
    }
}

// covers: S497
#[test]
fn a_record_a_crash_left_puts_the_stand_ins_level_back_at_the_next_launch() {
    let (backend, fake, store) = started();
    let record = store.0.borrow().record.clone();
    drop(backend);
    let mut next = self::backend(false);
    next.set_output_level(CABLE, 0.7);
    fake.0.borrow_mut().console = Some(CABLE.to_owned());
    fake.0.borrow_mut().multimedia = Some(CABLE.to_owned());
    store.0.borrow_mut().record = record;
    next.set_default_switch(Box::new(fake.clone()), Box::new(store.clone()));
    assert_eq!(fake.0.borrow().console.as_deref(), Some(SPEAKERS));
    near(level(&mut next, CABLE), 0.33);
}

// covers: S502, S507, S494
#[test]
fn the_first_start_after_the_update_folds_once_and_keeps_every_level() {
    for (master, old) in [(27.0, position_db(27.0)), (100.0, 0.0)] {
        let mut backend = updated(master);
        let _fakes = with_stand_in(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        let before = position_db(70.0) + old + position_db(60.0);
        let now = position_db(level(&mut backend, SPEAKERS) * 100.0) + gain_db(&backend, SPEAKERS);
        assert!(
            now <= before + 0.01 && now > before - 0.76,
            "{now} {before}"
        );
        near(gain_db(&backend, DESK), row_db(60.0, old));
        let row = |backend: &MockBackend, id: &str| {
            let outputs = backend.outputs();
            outputs
                .iter()
                .find(|output| output.id == id)
                .unwrap()
                .volume
        };
        assert_eq!(row(&backend, SPEAKERS), 100.0);
        assert_eq!(row(&backend, DESK), 60.0);
        let shown = backend.master_volume();
        assert_eq!(
            backend.master_view().notice,
            Some(MasterNotice::LowerNumber {
                before: master,
                now: shown,
            })
        );
        backend.dismiss_master_notice();
        assert_eq!(backend.master_view().notice, None);

        // A restart keeps the offset and folds nothing again.
        let stored = backend.stored_master();
        let left = level(&mut backend, SPEAKERS);
        backend.stop();
        backend.poll();
        backend.set_stored_master(stored);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        near(level(&mut backend, SPEAKERS), left);
        near(gain_db(&backend, DESK), row_db(60.0, old));
        assert_eq!(backend.master_view().notice, None);
    }
}

// covers: S502, S515
#[test]
fn the_fold_counts_row_60_of_a_default_output_that_played_before_the_update_and_is_off() {
    let mut backend = MockBackend::empty();
    backend.set_stored_master(None);
    backend.set_master_volume(27.0);
    // An output that is off at row 60 has no entry in the settings file, but
    // the level it had while it played is there.
    let played = BTreeMap::from([(SPEAKERS.to_owned(), 0.7)]);
    backend.set_local_volumes(LocalVolumes {
        remembered: played.clone(),
        left: played,
        ..LocalVolumes::default()
    });
    backend.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
    backend.connect_output(DESK, "Desk");
    backend.connect_output_as(CABLE, "Cable", OutputKind::Virtual);
    backend.read_decibels(false);
    backend.set_default_output(SPEAKERS);
    backend.set_output_level(SPEAKERS, 0.7);
    backend.set_output_level(CABLE, 0.33);
    backend.set_output_enabled(DESK, true).unwrap();
    backend.list_outputs().unwrap();
    let _fakes = with_stand_in(&mut backend);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    near(gain_db(&backend, DESK), row_db(60.0, position_db(27.0)));

    backend.set_output_enabled(SPEAKERS, true).unwrap();
    backend.poll();
    let before = position_db(70.0) + position_db(27.0) + position_db(60.0);
    let now = position_db(level(&mut backend, SPEAKERS) * 100.0) + gain_db(&backend, SPEAKERS);
    assert!(
        now <= before + 0.01 && now > before - 0.76,
        "{now} dB, {before} dB before the update"
    );
}

// covers: S469, S502
#[test]
fn a_start_with_every_speaker_off_folds_nothing_until_the_first_one_is_switched_on() {
    let mut backend = updated(27.0);
    let (fake, _store) = with_stand_in(&mut backend);
    backend.set_output_enabled(SPEAKERS, false).unwrap();
    backend.set_output_enabled(DESK, false).unwrap();
    for _ in 0..2 {
        backend.start(&SourceId::WholeSystem).unwrap();
        follow_default(&mut backend);
        assert_eq!(fake.0.borrow().console.as_deref(), Some(SPEAKERS));
        near(level(&mut backend, SPEAKERS), 0.7);
        near(backend.policy.settings(SPEAKERS).volume, 60.0);
        assert_eq!(backend.master_view().notice, None);
        backend.stop();
        backend.poll();
        near(level(&mut backend, SPEAKERS), 0.7);
        assert!(
            backend.stored_master().is_none(),
            "the fold is still to come"
        );
    }

    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.set_output_enabled(DESK, true).unwrap();
    assert_eq!(fake.0.borrow().console.as_deref(), Some(CABLE));
    near(gain_db(&backend, DESK), row_db(60.0, position_db(27.0)));
    let before = position_db(70.0) + position_db(27.0) + position_db(60.0);
    let now = position_db(level(&mut backend, SPEAKERS) * 100.0);
    assert!(
        now <= before + 0.01 && now > before - 0.76,
        "{now} {before}"
    );
    near(backend.policy.settings(SPEAKERS).volume, 100.0);

    // Off, the computer plays there itself again; on again, nothing folds.
    let folded = level(&mut backend, SPEAKERS);
    for on in [false, true] {
        backend.set_output_enabled(DESK, on).unwrap();
        follow_default(&mut backend);
        let console = if on { CABLE } else { SPEAKERS };
        assert_eq!(fake.0.borrow().console.as_deref(), Some(console));
        near(level(&mut backend, SPEAKERS), folded);
    }
    near(gain_db(&backend, DESK), row_db(60.0, position_db(27.0)));
}

// covers: S469, S502
#[test]
fn a_default_that_cant_move_plays_on_at_its_own_volume() {
    for record_fails in [true, false] {
        for on_at_start in [true, false] {
            let mut backend = updated(27.0);
            let (fake, store) = with_stand_in(&mut backend);
            store.0.borrow_mut().fails = record_fails;
            fake.0.borrow_mut().broken = !record_fails;
            backend.set_output_enabled(SPEAKERS, false).unwrap();
            backend.set_output_enabled(DESK, on_at_start).unwrap();
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            backend.set_output_enabled(DESK, true).unwrap();
            follow_default(&mut backend);
            assert_eq!(fake.0.borrow().console.as_deref(), Some(SPEAKERS));
            near(level(&mut backend, SPEAKERS), 0.7);
            near(gain_db(&backend, DESK), row_db(60.0, position_db(27.0)));
        }
    }
}

// covers: S470, S516
#[test]
fn a_default_that_cant_move_gives_the_presets_no_new_row() {
    let mut backend = updated(27.0);
    let (fake, _store) = with_stand_in(&mut backend);
    fake.0.borrow_mut().broken = true;
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    let folds = backend.take_row_folds();
    assert!(!folds.is_empty());
    assert!(folds.iter().all(|fold| fold.own == (60.0, 60.0)));
}

// covers: S470, S502
#[test]
fn a_fold_on_its_way_goes_on_when_the_user_takes_the_default_back() {
    let mut backend = updated(50.0);
    let (fake, _store) = with_stand_in(&mut backend);
    backend.delay_volume_writes();
    backend.start(&SourceId::WholeSystem).unwrap();
    assert!(backend.policy.settings(SPEAKERS).volume < 60.0);
    fake.0.borrow_mut().console = Some(SPEAKERS.to_owned());
    fake.0.borrow_mut().multimedia = Some(SPEAKERS.to_owned());
    follow_default(&mut backend);
    all_show(&mut backend);
    assert!(level(&mut backend, SPEAKERS) < 0.3);
    near(backend.policy.settings(SPEAKERS).volume, 100.0);
}

// covers: S507, S500
#[test]
fn a_first_start_found_muted_or_at_0_is_silent_and_says_so_until_the_first_move_or_unmute() {
    for (found, muted, unmutes) in [(0.7, true, true), (0.7, true, false), (0.0, false, false)] {
        let mut backend = updated(50.0);
        let _fakes = with_stand_in(&mut backend);
        backend.set_output_level(SPEAKERS, found);
        backend.mute_output(SPEAKERS, muted);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        assert_eq!(gain_of(&backend, DESK), Some(0.0));
        let view = backend.master_view();
        let (silence, notice) = if muted {
            (MasterSilence::Muted, MasterNotice::Muted)
        } else {
            (MasterSilence::Zero, MasterNotice::Zero)
        };
        assert_eq!((view.silence, view.notice), (silence, Some(notice)));
        assert_eq!(volume(&mut backend, CABLE).1, muted);
        let start = position_db(backend.master_volume());
        if unmutes {
            backend.mute_master(false);
        } else {
            let step = backend.master_volume() + 2.0;
            backend.set_output_level(CABLE, (step / 100.0) as f32);
            backend.mute_output(CABLE, false);
            backend.follow_volumes();
        }
        let view = backend.master_view();
        assert_eq!((view.silence, view.notice), (MasterSilence::None, None));
        let own = position_db(level(&mut backend, SPEAKERS) * 100.0);
        let others = gain_db(&backend, DESK) - row_db(60.0, 0.0);
        assert!(others.is_finite(), "it plays");
        let law = if found > 0.0 {
            // The old master at the level the fold left, moved with it.
            position_db(50.0) + own - start
        } else {
            own
        };
        assert!(others <= law + 0.01, "{others} over {law}");
    }
}

// covers: S507
#[test]
fn the_notice_that_the_computer_is_muted_goes_once_it_is_unmuted_at_0() {
    let mut backend = updated(50.0);
    let _fakes = with_stand_in(&mut backend);
    backend.set_output_level(SPEAKERS, 0.0);
    backend.mute_output(SPEAKERS, true);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    assert_eq!(backend.master_view().notice, Some(MasterNotice::Muted));
    backend.mute_output(CABLE, false);
    backend.follow_volumes();
    let view = backend.master_view();
    assert_eq!(view.silence, MasterSilence::Zero);
    assert_ne!(view.notice, Some(MasterNotice::Muted));
}

// covers: S506
#[test]
fn headphones_first_met_while_streaming_are_not_written_and_move_no_other_speaker() {
    let (mut backend, fake, _) = started();
    backend.set_master_volume(50.0);
    let heard = gain_db(&backend, DESK);
    backend.connect_output(HEADSET, "Headset");
    backend.set_output_level(HEADSET, 0.9);
    backend.set_default_output(HEADSET);
    {
        let mut fake = fake.0.borrow_mut();
        fake.console = Some(HEADSET.to_owned());
        fake.multimedia = Some(HEADSET.to_owned());
    }
    follow_default(&mut backend);
    near(level(&mut backend, HEADSET), 0.9);
    near(backend.master_volume(), 90.0);
    near(gain_db(&backend, DESK), heard);
    near(level(&mut backend, CABLE), 0.33);
    // Unplugged again: the speakers are the default once more.
    backend.disconnect_output(HEADSET);
    backend.set_default_output(SPEAKERS);
    {
        let mut fake = fake.0.borrow_mut();
        fake.console = Some(SPEAKERS.to_owned());
        fake.multimedia = Some(SPEAKERS.to_owned());
    }
    follow_default(&mut backend);
    near(backend.master_volume(), 50.0);
    near(gain_db(&backend, DESK), heard);
}

/// The whole system or one app, with AudioSync's own volume writes told apart
/// by their tag (`false`) or by what they set.
fn ways() -> [(SourceId, bool); 4] {
    let app = SourceId::App { root_pid: 4242 };
    [
        (SourceId::WholeSystem, false),
        (SourceId::WholeSystem, true),
        (app.clone(), false),
        (app, true),
    ]
}

/// Streaming with the volume of the speakers, the default output, at 50.
fn speakers_at_50(source: &SourceId, untagged: bool) -> (MockBackend, Shared<Fake>) {
    let mut backend = backend(untagged);
    backend.add_app(4242, "player.exe");
    let (fake, _) = with_stand_in(&mut backend);
    backend.start(source).unwrap();
    backend.poll();
    backend.set_master_volume(50.0);
    all_show(&mut backend);
    (backend, fake)
}

fn make_default(backend: &mut MockBackend, fake: &Shared<Fake>, id: &str) {
    picks_the_default(backend, fake, id);
    all_show(backend);
}

/// As [`make_default`], with the volume writes still on their way.
fn picks_the_default(backend: &mut MockBackend, fake: &Shared<Fake>, id: &str) {
    backend.set_default_output(id);
    {
        let mut fake = fake.0.borrow_mut();
        fake.console = Some(id.to_owned());
        fake.multimedia = Some(id.to_owned());
    }
    follow_default(backend);
}

/// Headphones at 90 take the default over, and the speakers play on.
fn headphones_in(backend: &mut MockBackend, fake: &Shared<Fake>) {
    backend.connect_output(HEADSET, "Headset");
    backend.set_output_level(HEADSET, 0.9);
    make_default(backend, fake, HEADSET);
}

fn headphones_out(backend: &mut MockBackend, fake: &Shared<Fake>) {
    backend.disconnect_output(HEADSET);
    make_default(backend, fake, SPEAKERS);
}

/// How loud output `id` is heard: its own volume, with AudioSync's gain unless
/// the source plays there itself, past every gain of AudioSync.
fn heard_db(backend: &mut MockBackend, id: &str) -> f64 {
    let own = if id == DESK {
        0.0
    } else {
        let (level, muted) = volume(backend, id);
        if muted {
            return f64::NEG_INFINITY;
        }
        position_db(f64::from(level) * 100.0)
    };
    let straight = backend
        .outputs()
        .into_iter()
        .any(|output| output.id == id && output.plays_original);
    let gain = if straight {
        1.0
    } else {
        gain_of(backend, id).unwrap_or(0.0)
    };
    own + 20.0 * f64::from(gain).log10()
}

fn speakers_heard_db(backend: &mut MockBackend) -> f64 {
    heard_db(backend, SPEAKERS)
}

// covers: S506
#[test]
fn a_speaker_that_plays_on_is_no_louder_once_it_is_the_default_output_again() {
    let mut louder = Vec::new();
    for (source, untagged) in ways() {
        for turned_down in [false, true] {
            let (mut backend, fake) = speakers_at_50(&source, untagged);
            headphones_in(&mut backend, &fake);
            if turned_down {
                backend.set_master_volume(40.0);
                all_show(&mut backend);
            }
            let before = speakers_heard_db(&mut backend);
            assert!(before.is_finite(), "the speakers play on");
            headphones_out(&mut backend, &fake);
            let by = speakers_heard_db(&mut backend) - before;
            if by > 0.1 {
                louder.push((source.clone(), untagged, turned_down, by));
            }
        }
    }
    assert!(louder.is_empty(), "louder, in dB: {louder:?}");
}

// covers: S506
#[test]
fn a_speaker_that_plays_on_keeps_its_level_as_another_output_becomes_the_default() {
    for (source, untagged) in ways() {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        let before = speakers_heard_db(&mut backend);
        headphones_in(&mut backend, &fake);
        let now = speakers_heard_db(&mut backend);
        assert!(
            (now - before).abs() < 0.1,
            "{now} dB after {before}: {source:?}, untagged {untagged}"
        );
    }
}

// covers: S506
#[test]
fn a_speaker_that_plays_on_stays_silent_as_a_muted_default_output_goes() {
    for (source, untagged) in ways() {
        for muted in [true, false] {
            let (mut backend, fake) = speakers_at_50(&source, untagged);
            headphones_in(&mut backend, &fake);
            if muted {
                backend.mute_master(true);
            } else {
                backend.set_master_volume(0.0);
            }
            all_show(&mut backend);
            assert_eq!(speakers_heard_db(&mut backend), f64::NEG_INFINITY);
            headphones_out(&mut backend, &fake);
            let now = speakers_heard_db(&mut backend);
            assert_eq!(
                now,
                f64::NEG_INFINITY,
                "{source:?}, untagged {untagged}, muted {muted}"
            );
        }
    }
}

/// Lowered at each return and never given back, the speakers would end lower
/// each round.
// covers: S506
#[test]
fn a_speaker_that_plays_on_keeps_its_level_through_two_rounds_of_headphones() {
    for (source, untagged) in ways() {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        let before = speakers_heard_db(&mut backend);
        let mut moved = Vec::new();
        for _ in 0..2 {
            headphones_in(&mut backend, &fake);
            moved.push(speakers_heard_db(&mut backend) - before);
            headphones_out(&mut backend, &fake);
            moved.push(speakers_heard_db(&mut backend) - before);
        }
        assert!(
            moved.iter().all(|by| by.abs() < 0.1),
            "in, out, in, out by {moved:?} dB: {source:?}, untagged {untagged}"
        );
    }
}

/// What the speakers lose as headphones at 90 go down to 40.
fn way_to_40() -> f64 {
    position_db(40.0) - position_db(90.0)
}

fn lets_time_pass(backend: &mut MockBackend) {
    for _ in 0..10 {
        backend.poll();
    }
    all_show(backend);
    backend.poll();
}

// covers: S529
#[test]
fn a_speaker_that_was_the_default_goes_down_with_the_others_and_never_above_its_level() {
    for (source, untagged) in ways() {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        let before = speakers_heard_db(&mut backend);
        headphones_in(&mut backend, &fake);
        let desk = gain_db(&backend, DESK);
        for (to, by) in [(40.0, way_to_40()), (90.0, 0.0), (100.0, 0.0)] {
            backend.set_master_volume(to);
            all_show(&mut backend);
            near(speakers_heard_db(&mut backend), before + by);
            if to < 90.0 {
                near(gain_db(&backend, DESK), desk + by);
            }
        }
    }
}

// covers: S529
#[test]
fn an_output_picked_by_hand_moves_neither_speaker() {
    for (source, untagged) in ways() {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        headphones_in(&mut backend, &fake);
        backend.set_output_enabled(HEADSET, true).unwrap();
        lets_time_pass(&mut backend);
        backend.set_master_volume(40.0);
        all_show(&mut backend);
        let before = speakers_heard_db(&mut backend);
        make_default(&mut backend, &fake, SPEAKERS);
        near(speakers_heard_db(&mut backend), before);
        near(level(&mut backend, HEADSET), 0.4);
        // Down again with the speakers as the default, and back.
        let master = backend.master_volume();
        backend.set_master_volume(master / 2.0);
        all_show(&mut backend);
        near(
            position_db(level(&mut backend, HEADSET) * 100.0),
            position_db(20.0),
        );
        backend.set_master_volume(100.0);
        all_show(&mut backend);
        near(level(&mut backend, HEADSET), 0.4);
    }
}

#[test]
#[ignore = "past its row and Master where the app plays there itself, as in every version so far: a repair of its own"]
fn a_speaker_picked_by_hand_is_no_louder_where_one_apps_own_sound_moves_there() {
    // No silent output to move the app to, so it plays on the default output itself.
    let mut backend = backend(false);
    let (fake, _) = with_stand_in(&mut backend);
    fake.0
        .borrow_mut()
        .endpoints
        .retain(|candidate| candidate.kind != OutputKind::Virtual);
    backend.add_app(4242, "player.exe");
    backend.connect_output(HEADSET, "Headset");
    backend.set_output_level(HEADSET, 0.9);
    backend.set_output_enabled(HEADSET, true).unwrap();
    backend.set_output_volume(HEADSET, 80.0);
    backend.play_on(4242, SPEAKERS);
    backend.start(&SourceId::App { root_pid: 4242 }).unwrap();
    backend.set_master_volume(40.0);
    lets_time_pass(&mut backend);
    let before = heard_db(&mut backend, HEADSET);
    backend.move_session(4242, SPEAKERS, HEADSET);
    make_default(&mut backend, &fake, HEADSET);
    backend.check_routing_now();
    lets_time_pass(&mut backend);
    let mut outputs = backend.outputs().into_iter();
    assert!(outputs.any(|output| output.id == HEADSET && output.plays_original));
    let now = heard_db(&mut backend, HEADSET);
    assert!((now - before).abs() < STEP_DB, "{before} and then {now} dB");
}

// covers: S525
#[test]
fn the_way_down_is_in_the_speakers_own_volume_and_goes_back_to_the_very_level() {
    for (source, untagged) in ways() {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        headphones_in(&mut backend, &fake);
        let found = volume(&mut backend, SPEAKERS);
        near(f64::from(found.0), 0.5);
        for percent in (40..90).rev() {
            backend.set_master_volume(f64::from(percent));
        }
        all_show(&mut backend);
        near(
            position_db(level(&mut backend, SPEAKERS) * 100.0),
            position_db(50.0) + way_to_40(),
        );
        near(gain_db(&backend, SPEAKERS), 0.0);
        backend.set_master_volume(90.0);
        all_show(&mut backend);
        assert_eq!(volume(&mut backend, SPEAKERS), found, "{source:?}");
    }
}

// covers: S529, S525
#[test]
fn a_volume_the_user_sets_on_that_speaker_is_its_level_from_there() {
    for (source, untagged) in ways() {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        headphones_in(&mut backend, &fake);
        backend.set_master_volume(40.0);
        all_show(&mut backend);
        backend.set_output_level(SPEAKERS, 0.3);
        backend.follow_volumes();
        all_show(&mut backend);
        near(level(&mut backend, SPEAKERS), 0.3);
        near(gain_db(&backend, SPEAKERS), 0.0);
        backend.set_master_volume(20.0);
        all_show(&mut backend);
        near(
            position_db(level(&mut backend, SPEAKERS) * 100.0),
            position_db(30.0) + position_db(20.0) - position_db(40.0),
        );
        backend.set_master_volume(90.0);
        all_show(&mut backend);
        near(level(&mut backend, SPEAKERS), 0.3);
        backend.stop();
        lets_time_pass(&mut backend);
        near(level(&mut backend, SPEAKERS), 0.3);
    }
}

// covers: S526
#[test]
fn a_mute_audiosync_wrote_there_before_it_was_the_default_again_is_not_its_users() {
    for (source, untagged) in ways() {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        headphones_in(&mut backend, &fake);
        backend.mute_master(true);
        all_show(&mut backend);
        for id in [SPEAKERS, HEADSET] {
            make_default(&mut backend, &fake, id);
            all_show(&mut backend);
        }
        backend.set_master_volume(90.0);
        all_show(&mut backend);
        let now = volume(&mut backend, SPEAKERS);
        assert_eq!(now, (0.5, false), "{source:?}, untagged {untagged}");
    }
}

// covers: S526, S527
#[test]
fn a_mute_audiosync_wrote_to_headphones_unplugged_since_is_not_their_users() {
    for (source, untagged) in ways() {
        for stopped in [false, true] {
            let (mut backend, fake) = speakers_at_50(&source, untagged);
            headphones_in(&mut backend, &fake);
            backend.set_output_enabled(HEADSET, true).unwrap();
            make_default(&mut backend, &fake, SPEAKERS);
            backend.mute_master(true);
            all_show(&mut backend);
            assert!(volume(&mut backend, HEADSET).1, "they play on, muted");
            make_default(&mut backend, &fake, HEADSET);
            backend.disconnect_output(HEADSET);
            make_default(&mut backend, &fake, SPEAKERS);
            if stopped {
                backend.stop();
                lets_time_pass(&mut backend);
            }
            backend.connect_output(HEADSET, "Headset");
            if stopped {
                follow_default(&mut backend);
                lets_time_pass(&mut backend);
            } else {
                for id in [HEADSET, SPEAKERS] {
                    make_default(&mut backend, &fake, id);
                }
                backend.set_master_volume(90.0);
            }
            all_show(&mut backend);
            let (_, muted) = volume(&mut backend, HEADSET);
            assert!(!muted, "{source:?}, untagged {untagged}, stopped {stopped}");
        }
    }
}

// covers: S526
#[test]
fn while_the_master_is_silent_that_speaker_is_muted_and_gets_its_own_mute_back() {
    for (source, untagged) in ways() {
        for own_mute in [false, true] {
            let (mut backend, fake) = speakers_at_50(&source, untagged);
            headphones_in(&mut backend, &fake);
            if own_mute {
                backend.mute_output(SPEAKERS, true);
                all_show(&mut backend);
            }
            for at_0 in [false, true] {
                if at_0 {
                    backend.set_master_volume(0.0);
                } else {
                    backend.mute_master(true);
                }
                all_show(&mut backend);
                assert_eq!(
                    volume(&mut backend, SPEAKERS),
                    (0.5, true),
                    "{source:?}, untagged {untagged}, at 0 {at_0}"
                );
                if at_0 {
                    backend.set_master_volume(90.0);
                } else {
                    backend.mute_master(false);
                }
                all_show(&mut backend);
                assert_eq!(volume(&mut backend, SPEAKERS), (0.5, own_mute));
            }
        }
    }
}

// covers: S526
#[test]
fn a_speaker_its_user_left_at_0_is_not_muted_with_the_master_so_a_raise_brings_it_back() {
    for (source, untagged) in ways() {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        backend.set_output_level(SPEAKERS, 0.0);
        backend.follow_volumes();
        headphones_in(&mut backend, &fake);
        backend.mute_master(true);
        all_show(&mut backend);
        assert_eq!(volume(&mut backend, SPEAKERS), (0.0, false), "{source:?}");
        make_default(&mut backend, &fake, SPEAKERS);
        backend.set_output_level(SPEAKERS, 0.5);
        backend.follow_volumes();
        assert!(speakers_heard_db(&mut backend).is_finite(), "{source:?}");
    }
}

// covers: S525, S526
#[test]
fn a_speaker_back_as_the_default_before_its_mute_shows_makes_no_sound() {
    for untagged in [false, true] {
        let (mut backend, fake) = speakers_at_50(&SourceId::App { root_pid: 4242 }, untagged);
        headphones_in(&mut backend, &fake);
        backend.delay_volume_writes();
        backend.mute_master(true);
        assert!(!volume(&mut backend, SPEAKERS).1, "no write shows yet");
        assert!(speakers_heard_db(&mut backend).is_infinite());
        picks_the_default(&mut backend, &fake, SPEAKERS);
        let now = speakers_heard_db(&mut backend);
        assert!(now.is_infinite(), "untagged {untagged}: {now} dB");
        all_show(&mut backend);
        assert!(speakers_heard_db(&mut backend).is_infinite());
        backend.mute_master(false);
        all_show(&mut backend);
        let by = speakers_heard_db(&mut backend) - position_db(50.0);
        assert!(by.abs() < STEP_DB, "untagged {untagged}: {by} dB off");
    }
}

// covers: S529
#[test]
fn a_move_down_right_before_another_output_is_the_default_is_the_speakers_level() {
    for (source, untagged) in ways() {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.9);
        backend.delay_volume_writes();
        backend.set_master_volume(20.0);
        picks_the_default(&mut backend, &fake, HEADSET);
        all_show(&mut backend);
        for master in [10.0, 90.0] {
            backend.set_master_volume(master);
            all_show(&mut backend);
        }
        let by = speakers_heard_db(&mut backend) - position_db(20.0);
        assert!(
            by.abs() < STEP_DB,
            "{source:?}, untagged {untagged}: {by} dB off"
        );
    }
}

// covers: S525, S529
#[test]
fn a_small_last_step_that_shows_only_beside_another_default_is_the_speakers_level() {
    let mut wrong = Vec::new();
    for (source, untagged) in ways() {
        for (before, last) in [(40.0, 42.0), (42.0, 40.0)] {
            // Past a tagged write that hasn't shown, the quieter level counts.
            let own = if untagged {
                last
            } else {
                f64::min(last, before)
            };
            for shows_first in [false, true] {
                let (mut backend, fake) = speakers_at_50(&source, untagged);
                backend.connect_output(HEADSET, "Headset");
                backend.set_output_level(HEADSET, 0.9);
                backend.set_master_volume(before);
                all_show(&mut backend);
                backend.delay_volume_writes();
                backend.set_master_volume(last);
                picks_the_default(&mut backend, &fake, HEADSET);
                if shows_first {
                    all_show(&mut backend);
                }
                for (master, way) in [(45.0, position_db(50.0)), (90.0, 0.0)] {
                    backend.set_master_volume(master);
                    all_show(&mut backend);
                    let heard = speakers_heard_db(&mut backend) - way;
                    let order = format!(
                        "{source:?}, untagged {untagged}, {before} then {last}, shows first \
                         {shows_first}, master {master}: {heard:.2} dB"
                    );
                    let range = position_db(own) - STEP_DB..position_db(last) + STEP_DB;
                    if !range.contains(&heard) {
                        wrong.push(order);
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Its user moves the speakers in the system while the mute that goes with the
/// master's is still on its way.
// covers: S526
#[test]
fn a_move_its_user_makes_before_audiosyncs_mute_shows_leaves_the_mute_audiosyncs() {
    for (source, untagged) in ways() {
        for stops in [false, true] {
            let (mut backend, fake) = speakers_at_50(&source, untagged);
            headphones_in(&mut backend, &fake);
            backend.delay_volume_writes();
            backend.mute_master(true);
            backend.set_output_level(SPEAKERS, 0.3);
            backend.follow_volumes();
            all_show(&mut backend);
            let order = format!("{source:?}, untagged {untagged}, stops {stops}");
            assert_eq!(volume(&mut backend, SPEAKERS), (0.3, true), "{order}");
            if stops {
                backend.stop();
            } else {
                backend.mute_master(false);
            }
            lets_time_pass(&mut backend);
            assert_eq!(volume(&mut backend, SPEAKERS), (0.3, false), "{order}");
        }
    }
}

/// The headphones go and the system takes the silent output by itself, so the
/// stop sends its sound back to the speakers. Picked by hand, it stays there.
// covers: S527, S469
#[test]
fn speakers_that_get_the_sound_back_from_the_silent_output_at_the_stop_keep_their_level() {
    for untagged in [false, true] {
        for unplugs in [true, false] {
            let (mut backend, fake) = speakers_at_50(&SourceId::WholeSystem, untagged);
            headphones_in(&mut backend, &fake);
            backend.set_master_volume(40.0);
            all_show(&mut backend);
            if unplugs {
                backend.disconnect_output(HEADSET);
                let endpoints = &mut fake.0.borrow_mut().endpoints;
                endpoints.retain(|endpoint| endpoint.id != HEADSET);
            }
            make_default(&mut backend, &fake, CABLE);
            let kept = volume(&mut backend, SPEAKERS);
            near(
                position_db(f64::from(kept.0) * 100.0),
                position_db(50.0) + way_to_40(),
            );
            backend.stop();
            lets_time_pass(&mut backend);
            let (default, expected) = if unplugs {
                (SPEAKERS, kept)
            } else {
                (CABLE, (0.5, false))
            };
            let order = format!("untagged {untagged}, unplugs {unplugs}");
            assert_eq!(fake.0.borrow().console.as_deref(), Some(default), "{order}");
            assert_eq!(volume(&mut backend, SPEAKERS), expected, "{order}");
        }
    }
}

// covers: S527, S526
#[test]
fn headphones_away_at_the_stop_get_their_level_and_mute_back_as_the_default_too() {
    for (source, untagged) in ways() {
        for silent in [false, true] {
            let (mut backend, fake) = speakers_at_50(&source, untagged);
            headphones_in(&mut backend, &fake);
            backend.set_output_enabled(HEADSET, true).unwrap();
            make_default(&mut backend, &fake, SPEAKERS);
            if silent {
                backend.mute_master(true);
            } else {
                backend.set_master_volume(20.0);
            }
            all_show(&mut backend);
            let left = volume(&mut backend, HEADSET);
            assert!(left.1 || left.0 < 0.8, "they went down: {left:?}");
            backend.disconnect_output(HEADSET);
            follow_default(&mut backend);
            backend.stop();
            lets_time_pass(&mut backend);
            backend.connect_output(HEADSET, "Headset");
            assert_eq!(volume(&mut backend, HEADSET), left);
            make_default(&mut backend, &fake, HEADSET);
            lets_time_pass(&mut backend);
            assert_eq!(
                volume(&mut backend, HEADSET),
                (0.9, false),
                "{source:?}, untagged {untagged}, silent {silent}"
            );
            near(backend.master_volume(), 90.0);
        }
    }
}

/// Below the lowest level AudioSync writes, which would be above the one its user set.
// covers: S525
#[test]
fn a_speaker_set_below_the_lowest_level_written_is_never_turned_up_to_it() {
    let mut wrong = Vec::new();
    for (source, untagged) in ways() {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        headphones_in(&mut backend, &fake);
        backend.set_output_level(SPEAKERS, 0.02);
        all_show(&mut backend);
        backend.set_master_volume(40.0);
        all_show(&mut backend);
        let beside = level(&mut backend, SPEAKERS);
        if (beside - 0.02).abs() > 1e-6 {
            wrong.push((source.clone(), untagged, beside));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The mute, the unmute and a move its user makes before the mute shows.
// covers: S526
#[test]
fn an_unmute_before_audiosyncs_mute_shows_leaves_no_mute_behind_a_move_of_its_users() {
    let mut wrong = Vec::new();
    for (source, untagged) in ways() {
        for shows_first in [false, true] {
            let (mut backend, fake) = speakers_at_50(&source, untagged);
            headphones_in(&mut backend, &fake);
            backend.delay_volume_writes();
            backend.mute_master(true);
            backend.mute_master(false);
            backend.set_output_level(SPEAKERS, 0.3);
            if shows_first {
                while !volume(&mut backend, SPEAKERS).1 {
                    assert!(backend.apply_late_write(), "the mute never shows");
                }
            }
            backend.follow_volumes();
            let mut now = Vec::new();
            for stops in [false, true] {
                if stops {
                    backend.stop();
                }
                lets_time_pass(&mut backend);
                now.push(volume(&mut backend, SPEAKERS));
            }
            if now != [(0.3, false); 2] {
                wrong.push((source.clone(), untagged, shows_first, now));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// covers: S526, S527
#[test]
fn a_mute_of_audiosyncs_on_the_default_output_stays_its_own_over_a_stop_and_a_quit() {
    let mut wrong = Vec::new();
    for (source, untagged) in ways() {
        for (quits, his) in [(false, false), (true, false), (false, true), (true, true)] {
            let (mut backend, mut fake) = speakers_at_50(&source, untagged);
            headphones_in(&mut backend, &fake);
            backend.mute_master(true);
            all_show(&mut backend);
            headphones_out(&mut backend, &fake);
            if his {
                for muted in [false, true] {
                    backend.mute_master(muted);
                    all_show(&mut backend);
                }
            }
            backend.stop();
            lets_time_pass(&mut backend);
            assert_eq!(volume(&mut backend, SPEAKERS), (0.5, true));
            backend.connect_output(HEADSET, "Headset");
            if quits {
                backend = relaunched(&mut backend, SPEAKERS, None);
                backend.add_app(4242, "player.exe");
                backend.read_decibels(untagged);
                fake = with_stand_in(&mut backend).0;
                backend.list_outputs().unwrap();
                lets_time_pass(&mut backend);
            }
            make_default(&mut backend, &fake, HEADSET);
            backend.mute_master(false);
            backend.start(&source).unwrap();
            lets_time_pass(&mut backend);
            let now = volume(&mut backend, SPEAKERS);
            if now != (0.5, his) {
                wrong.push((source.clone(), untagged, quits, his, now));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// covers: S527, S529
#[test]
fn a_level_of_audiosyncs_that_shows_only_after_the_stop_is_not_its_users() {
    let mut wrong = Vec::new();
    for (source, untagged) in ways() {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        headphones_in(&mut backend, &fake);
        backend.set_master_volume(45.0);
        all_show(&mut backend);
        let older = volume(&mut backend, SPEAKERS);
        assert!(older.0 < 0.4, "they went down: {older:?}");
        backend.delay_volume_writes();
        backend.set_master_volume(60.0);
        backend.apply_late_writes_to(HEADSET);
        backend.follow_volumes();
        passes(&mut backend, LATE_WRITE * 2);
        assert_eq!(volume(&mut backend, SPEAKERS), older);
        backend.stop();
        backend.poll();
        lets_time_pass(&mut backend);
        let now = volume(&mut backend, SPEAKERS);
        if now != (0.5, false) {
            wrong.push((source.clone(), untagged, now));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Beside the headphones the user drags Master by `drag`, up and back at its end, and none of it shows
/// on the speakers yet. Returns the others' gain from before the raise, and where the speakers are at
/// its top and after it.
fn up_and_back(
    (source, untagged): (&SourceId, bool),
    drag: &[f64],
) -> (MockBackend, Shared<Fake>, f64, [f64; 2]) {
    let (mut backend, fake) = speakers_at_50(source, untagged);
    headphones_in(&mut backend, &fake);
    let at = [60.0, 30.0].map(|to| {
        backend.set_master_volume(to);
        all_show(&mut backend);
        level(&mut backend, SPEAKERS)
    });
    assert!(at[0] > at[1] + 0.05, "{at:?}");
    let others = gain_db(&backend, DESK);
    if drag[0] < 60.0 {
        backend.set_master_volume(90.0);
        all_show(&mut backend);
    }
    backend.delay_volume_writes();
    for to in drag {
        backend.set_master_volume(*to);
        backend.apply_late_writes_to(HEADSET);
        backend.follow_volumes();
    }
    (backend, fake, others, at)
}

const UP_AND_BACK: [&[f64]; 2] = [&[60.0, 30.0], &[30.0, 60.0, 30.0]];

/// Late writes show until the speakers are at `at`.
fn speakers_pass(backend: &mut MockBackend, at: f64) {
    while (level(backend, SPEAKERS) - at).abs() > 0.001 {
        assert!(backend.apply_late_write());
    }
}

/// At the stop the speakers show the raise, which is no move of the user's there.
// covers: S506, S525
#[test]
fn master_up_and_back_right_before_a_pull_and_a_stop_leaves_nobody_louder() {
    let mut wrong = Vec::new();
    for (source, untagged) in ways() {
        for drag in UP_AND_BACK {
            let (mut backend, fake, others, [up, down]) = up_and_back((&source, untagged), drag);
            picks_the_default(&mut backend, &fake, SPEAKERS);
            speakers_pass(&mut backend, down);
            backend.follow_volumes();
            speakers_pass(&mut backend, up);
            backend.stop();
            all_show(&mut backend);
            picks_the_default(&mut backend, &fake, HEADSET);
            backend.start(&source).unwrap();
            all_show(&mut backend);
            let by = gain_db(&backend, DESK) - others;
            if by.abs() > STEP_DB {
                wrong.push(format!(
                    "{source:?}, untagged {untagged}, {drag:?}: {by:.2} dB"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// covers: S525, S527
#[test]
fn master_up_and_back_right_before_a_stop_gives_the_speakers_their_own_level_back() {
    let mut wrong = Vec::new();
    for (source, untagged) in ways() {
        for drag in UP_AND_BACK {
            let (mut backend, _fake, _, [up, down]) = up_and_back((&source, untagged), drag);
            speakers_pass(&mut backend, down);
            backend.follow_volumes();
            speakers_pass(&mut backend, up);
            backend.stop();
            backend.poll();
            lets_time_pass(&mut backend);
            let now = volume(&mut backend, SPEAKERS);
            if now != (0.5, false) {
                wrong.push(format!(
                    "{source:?}, untagged {untagged}, {drag:?}: {now:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The speakers show the raise right before the headphones go or right after, and the way back only then.
// covers: S506, S525
#[test]
fn master_up_and_back_right_before_a_pull_moves_no_other_speaker() {
    let mut wrong = Vec::new();
    for (source, untagged) in ways() {
        for (drag, shows_first) in UP_AND_BACK
            .into_iter()
            .flat_map(|drag| [(drag, true), (drag, false)])
        {
            let (mut backend, fake, others, [up, _]) = up_and_back((&source, untagged), drag);
            if shows_first {
                speakers_pass(&mut backend, up);
                backend.follow_volumes();
            }
            picks_the_default(&mut backend, &fake, SPEAKERS);
            speakers_pass(&mut backend, up);
            backend.follow_volumes();
            let raised = gain_db(&backend, DESK) - others;
            all_show(&mut backend);
            let after = gain_db(&backend, DESK) - others;
            if raised.abs() > STEP_DB || after.abs() > STEP_DB {
                wrong.push(format!(
                    "{source:?}, untagged {untagged}, {drag:?}, shows first {shows_first}: {raised:.2} and {after:.2} dB"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The way back from the first raise is still to show as Master goes up again.
// covers: S525, S527
#[test]
fn master_up_again_right_after_up_and_back_brings_the_speakers_to_their_own_level() {
    let mut wrong = Vec::new();
    for (source, untagged) in ways() {
        let (mut backend, _fake, _, [_, down]) = up_and_back((&source, untagged), &[100.0, 30.0]);
        near(level(&mut backend, SPEAKERS), down);
        speakers_pass(&mut backend, 0.5);
        backend.follow_volumes();
        backend.set_master_volume(100.0);
        backend.apply_late_writes_to(HEADSET);
        backend.follow_volumes();
        all_show(&mut backend);
        let now = level(&mut backend, SPEAKERS);
        if (now - 0.5).abs() > 0.001 {
            wrong.push(format!("{source:?}, untagged {untagged}: {now:.3}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// covers: S506, S525
#[test]
fn a_move_of_the_users_right_after_master_up_and_back_and_a_pull_counts_at_once() {
    let source = SourceId::App { root_pid: 4242 };
    for untagged in [false, true] {
        for drag in UP_AND_BACK {
            let (mut backend, fake, others, [_, down]) = up_and_back((&source, untagged), drag);
            picks_the_default(&mut backend, &fake, SPEAKERS);
            while backend.apply_late_write() {
                backend.follow_volumes();
            }
            backend.set_output_level(SPEAKERS, down as f32 / 2.0);
            backend.follow_volumes();
            let by = gain_db(&backend, DESK) - others;
            assert!(by < -3.0, "untagged {untagged}, {drag:?}: {by:.2} dB");
        }
    }
}

// covers: S506, S528
#[test]
fn a_speaker_on_its_way_to_its_lowest_that_is_the_default_again_moves_no_other() {
    for (source, untagged) in ways() {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        headphones_in(&mut backend, &fake);
        backend.set_output_level(SPEAKERS, 0.13);
        backend.follow_volumes();
        backend.delay_volume_writes();
        backend.set_master_volume(40.0);
        backend.apply_late_writes_to(HEADSET);
        backend.follow_volumes();
        let before = gain_db(&backend, DESK);
        picks_the_default(&mut backend, &fake, SPEAKERS);
        let at_once = gain_db(&backend, DESK) - before;
        all_show(&mut backend);
        assert!(level(&mut backend, SPEAKERS) < 0.1);
        let shown = gain_db(&backend, DESK) - before;
        assert!(
            at_once.abs() < STEP_DB && shown.abs() < STEP_DB,
            "{source:?}, untagged {untagged}: {at_once:.2} and then {shown:.2} dB"
        );
    }
}

// covers: S527
#[test]
fn a_speaker_down_to_its_lowest_gets_its_level_back_at_the_stop() {
    for (source, untagged) in ways() {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        headphones_in(&mut backend, &fake);
        backend.set_master_volume(3.0);
        all_show(&mut backend);
        assert!(level(&mut backend, SPEAKERS) < 0.1);
        backend.stop();
        lets_time_pass(&mut backend);
        let now = volume(&mut backend, SPEAKERS);
        assert_eq!(now, (0.5, false), "{source:?}, untagged {untagged}");
    }
}

// covers: S527
#[test]
fn a_stop_puts_the_level_back_except_on_the_output_the_sound_goes_to() {
    for (source, untagged) in ways() {
        for (muted, unplugs) in [(false, false), (true, false), (false, true), (true, true)] {
            let (mut backend, fake) = speakers_at_50(&source, untagged);
            headphones_in(&mut backend, &fake);
            backend.set_master_volume(40.0);
            if muted {
                backend.mute_master(true);
            }
            all_show(&mut backend);
            if unplugs {
                headphones_out(&mut backend, &fake);
            }
            let kept = volume(&mut backend, SPEAKERS);
            assert_eq!(kept.1, muted);
            backend.stop();
            lets_time_pass(&mut backend);
            let expected = if unplugs { kept } else { (0.5, false) };
            assert_eq!(
                volume(&mut backend, SPEAKERS),
                expected,
                "{source:?}, untagged {untagged}, muted {muted}, unplugs {unplugs}"
            );
        }
    }
}

// covers: S527
#[test]
fn that_speaker_switched_off_gets_its_level_back_and_goes_down_again_when_switched_on() {
    for (source, untagged) in ways() {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        headphones_in(&mut backend, &fake);
        backend.set_master_volume(40.0);
        all_show(&mut backend);
        let heard = speakers_heard_db(&mut backend);
        backend.set_output_enabled(SPEAKERS, false).unwrap();
        lets_time_pass(&mut backend);
        assert_eq!(volume(&mut backend, SPEAKERS), (0.5, false));
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        lets_time_pass(&mut backend);
        near(speakers_heard_db(&mut backend), heard);
        near(gain_db(&backend, SPEAKERS), 0.0);
    }
}

// covers: S527
#[test]
fn after_a_kill_the_next_launch_puts_the_level_back_unless_it_is_the_default_then() {
    for untagged in [false, true] {
        for muted in [false, true] {
            for default in [HEADSET, SPEAKERS] {
                let (mut backend, fake) = speakers_at_50(&SourceId::WholeSystem, untagged);
                headphones_in(&mut backend, &fake);
                backend.set_master_volume(40.0);
                if muted {
                    backend.mute_master(true);
                }
                all_show(&mut backend);
                let kept = volume(&mut backend, SPEAKERS);
                assert_ne!(kept, (0.5, false), "nothing was written");
                let mut next = relaunched(&mut backend, default, None);
                next.read_decibels(untagged);
                next.list_outputs().unwrap();
                lets_time_pass(&mut next);
                let expected = if default == SPEAKERS {
                    kept
                } else {
                    (0.5, false)
                };
                assert_eq!(volume(&mut next, SPEAKERS), expected, "{default}, {muted}");
            }
        }
    }
}

/// Down to 40, AudioSync quits and starts with the headphones in, then they
/// go: the speakers are heard no louder than before.
// covers: S529, S527
#[test]
fn the_next_session_goes_on_from_that_level_and_gain() {
    for untagged in [false, true] {
        let (mut backend, fake) = speakers_at_50(&SourceId::WholeSystem, untagged);
        headphones_in(&mut backend, &fake);
        backend.set_master_volume(40.0);
        all_show(&mut backend);
        let heard = speakers_heard_db(&mut backend);
        backend.stop();
        lets_time_pass(&mut backend);
        let mut next = relaunched(&mut backend, HEADSET, None);
        next.read_decibels(untagged);
        next.list_outputs().unwrap();
        next.start(&SourceId::WholeSystem).unwrap();
        lets_time_pass(&mut next);
        near(speakers_heard_db(&mut next), heard);
        next.disconnect_output(HEADSET);
        next.set_default_output(SPEAKERS);
        follow_default(&mut next);
        all_show(&mut next);
        near(speakers_heard_db(&mut next), heard);
        next.stop();
        lets_time_pass(&mut next);
        near(
            position_db(level(&mut next, SPEAKERS) * 100.0),
            position_db(50.0) + way_to_40(),
        );
    }
}

// covers: S528
#[test]
fn a_speaker_that_refuses_the_write_goes_down_by_gain_and_its_row_takes_it() {
    let app = SourceId::App { root_pid: 4242 };
    for source in [SourceId::WholeSystem, app.clone()] {
        for ignores in [false, true] {
            let (mut backend, fake) = speakers_at_50(&source, ignores);
            headphones_in(&mut backend, &fake);
            let before = speakers_heard_db(&mut backend);
            if ignores {
                backend.ignore_volume_writes(true);
                // The headphones' own system slider still works.
                backend.set_output_level(HEADSET, 0.4);
                backend.follow_volumes();
            } else {
                backend.refuse_volume_writes_to(SPEAKERS, true);
                backend.set_master_volume(40.0);
            }
            all_show(&mut backend);
            backend.poll();
            near(level(&mut backend, SPEAKERS), 0.5);
            near(speakers_heard_db(&mut backend), before + way_to_40());
            if source == app {
                let heard = speakers_heard_db(&mut backend);
                headphones_out(&mut backend, &fake);
                let by = speakers_heard_db(&mut backend) - heard;
                assert!((-1.0..=0.01).contains(&by), "{by} dB, ignores {ignores}");
                near(level(&mut backend, SPEAKERS), 0.5);
            }
        }
    }
}

/// Where the speakers refuse a mute, AudioSync's gain keeps them silent, and that silence isn't theirs
/// to keep once they are the default.
// covers: S526, S528
#[test]
fn a_speaker_that_refuses_the_mute_plays_again_after_a_pull_under_a_silent_master() {
    for (source, untagged) in ways() {
        for (refuses_all, at_zero, starts_silent) in [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, true, false),
            (false, false, true),
            (true, true, true),
        ] {
            let case = format!("{source:?}, {untagged}, {refuses_all}, {at_zero}, {starts_silent}");
            let (mut backend, fake) = speakers_at_50(&source, untagged);
            headphones_in(&mut backend, &fake);
            backend.refuse_mute_writes_to(SPEAKERS, true);
            backend.refuse_volume_writes_to(SPEAKERS, refuses_all);
            backend.set_master_volume(40.0);
            all_show(&mut backend);
            if starts_silent {
                backend.stop();
                lets_time_pass(&mut backend);
            }
            if at_zero {
                backend.set_master_volume(0.0);
            } else {
                backend.mute_master(true);
            }
            all_show(&mut backend);
            if starts_silent {
                backend.start(&source).unwrap();
                all_show(&mut backend);
            }
            assert_eq!(gain_of(&backend, SPEAKERS), Some(0.0), "{case}");
            headphones_out(&mut backend, &fake);
            // Refusing its way down too, its row takes what the gain had before the silence, but not where
            // the original sound plays there.
            let app = source != SourceId::WholeSystem;
            let way = if app && refuses_all && !starts_silent {
                way_to_40()
            } else {
                0.0
            };
            let row = backend.policy.settings(SPEAKERS).volume;
            assert_eq!(row, follower_row(100.0, way), "{case}");
            backend.refuse_volume_writes_to(SPEAKERS, false);
            backend.set_master_volume(50.0);
            all_show(&mut backend);
            near(level(&mut backend, SPEAKERS), 0.5);
        }
    }
}

fn assert_the_row_is_whole(backend: &MockBackend, case: &str) {
    let row = backend.policy.settings(SPEAKERS).volume;
    assert_eq!(row, 100.0, "{case}");
}

/// As in random orders 973 and 1645: Master is moved on the speakers right before headphones muted in the
/// system are picked, so all AudioSync writes the speakers there is a mute, and no level their row could owe.
// covers: S528, S529
#[test]
fn speakers_left_right_after_a_move_of_master_and_picked_again_keep_their_row() {
    for (source, untagged) in ways() {
        let case = format!("{source:?}, {untagged}");
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        backend.connect_output(HEADSET, "Headset");
        backend.mute_output(HEADSET, true);
        backend.set_master_volume(8.0);
        all_show(&mut backend);
        backend.delay_volume_writes();
        backend.set_master_volume(43.0);
        picks_the_default(&mut backend, &fake, HEADSET);
        while level(&mut backend, SPEAKERS) < 0.4 {
            assert!(backend.apply_late_write(), "{case}");
            backend.follow_volumes();
        }
        picks_the_default(&mut backend, &fake, SPEAKERS);
        all_show(&mut backend);
        all_show(&mut backend);
        assert_the_row_is_whole(&backend, &case);
        backend.mute_master(false);
        all_show(&mut backend);
        near(speakers_heard_db(&mut backend), position_db(43.0));
    }
}

/// AudioSync started again beside the headphones, with Master at 40: the speakers go down from their own
/// level, and until that shows AudioSync's gain has all of the way.
fn started_with_the_speakers_on_their_way(source: &SourceId, untagged: bool) -> MockBackend {
    let (mut backend, fake) = speakers_at_50(source, untagged);
    headphones_in(&mut backend, &fake);
    backend.set_master_volume(40.0);
    all_show(&mut backend);
    backend.stop();
    lets_time_pass(&mut backend);
    let mut next = relaunched(&mut backend, HEADSET, None);
    next.read_decibels(untagged);
    next.add_app(4242, "player.exe");
    next.list_outputs().unwrap();
    next.delay_volume_writes();
    next.start(source).unwrap();
    follow_default(&mut next);
    near(level(&mut next, SPEAKERS), 0.5);
    near(
        speakers_heard_db(&mut next),
        position_db(50.0) + way_to_40(),
    );
    next
}

/// As in random order 5225: the speakers refuse a mute, and their level for Master at 40 shows only once
/// Master is muted. It then took the whole way, so nothing of that is left for their row.
// covers: S526, S528
#[test]
fn speakers_whose_level_shows_under_a_muted_master_keep_their_row() {
    for untagged in [false, true] {
        let mut backend = started_with_the_speakers_on_their_way(&SourceId::WholeSystem, untagged);
        backend.refuse_mute_writes_to(SPEAKERS, true);
        backend.mute_master(true);
        all_show(&mut backend);
        backend.disconnect_output(HEADSET);
        backend.set_default_output(SPEAKERS);
        follow_default(&mut backend);
        all_show(&mut backend);
        assert_the_row_is_whole(&backend, &format!("untagged {untagged}"));
        near(
            speakers_heard_db(&mut backend),
            position_db(50.0) + way_to_40(),
        );
    }
}

/// As in random order 5428: a launch gives the speakers the level of their user, and before that could have
/// been read they are picked, Master is moved and the start comes. That level isn't AudioSync's to count.
// covers: S527, S528
#[test]
fn speakers_picked_right_after_a_launch_gave_their_level_back_keep_their_row() {
    for untagged in [false, true] {
        let (mut backend, fake) = speakers_at_50(&SourceId::WholeSystem, untagged);
        headphones_in(&mut backend, &fake);
        backend.set_master_volume(40.0);
        all_show(&mut backend);
        let mut next = relaunched(&mut backend, HEADSET, None);
        next.read_decibels(untagged);
        next.list_outputs().unwrap();
        for _ in 0..10 {
            next.poll();
        }
        near(level(&mut next, SPEAKERS), 0.5);
        next.delay_volume_writes();
        next.set_default_output(SPEAKERS);
        follow_default(&mut next);
        next.set_master_volume(100.0);
        next.start(&SourceId::WholeSystem).unwrap();
        next.poll();
        all_show(&mut next);
        all_show(&mut next);
        assert_the_row_is_whole(&next, &format!("untagged {untagged}"));
        near(speakers_heard_db(&mut next), 0.0);
    }
}

/// As in random order 2781: Master is moved on right after the speakers are picked again. AudioSync's gain
/// takes what their level doesn't show yet, and nothing of what it does.
// covers: S525
#[test]
fn speakers_picked_again_are_no_quieter_than_their_volume_once_it_shows() {
    for untagged in [false, true] {
        let mut backend = started_with_the_speakers_on_their_way(&SourceId::WholeSystem, untagged);
        backend.set_default_output(SPEAKERS);
        follow_default(&mut backend);
        let to = backend.master_volume() * 0.9;
        backend.set_master_volume(to);
        let mut waits = true;
        while waits {
            let heard = speakers_heard_db(&mut backend);
            assert!(
                heard > position_db(to) - STEP_DB,
                "{heard} dB on the way to {}, untagged {untagged}",
                position_db(to)
            );
            waits = backend.apply_late_write();
            backend.follow_volumes();
        }
        near(speakers_heard_db(&mut backend), position_db(to));
    }
}

/// Nor any louder than before: AudioSync's gain goes on with the part their level doesn't show yet.
// covers: S525, S528
#[test]
fn speakers_picked_again_before_their_way_down_shows_are_no_louder_than_before() {
    let source = SourceId::App { root_pid: 4242 };
    for untagged in [false, true] {
        let mut backend = started_with_the_speakers_on_their_way(&source, untagged);
        let before = speakers_heard_db(&mut backend);
        backend.set_default_output(SPEAKERS);
        follow_default(&mut backend);
        let mut waits = true;
        while waits {
            let heard = speakers_heard_db(&mut backend);
            assert!(
                heard <= before + STEP_DB,
                "from {before} to {heard} dB, untagged {untagged}"
            );
            waits = backend.apply_late_write();
            backend.follow_volumes();
        }
        near(speakers_heard_db(&mut backend), before);
        assert_the_row_is_whole(&backend, &format!("untagged {untagged}"));
    }
}

/// As in random order 1724: the speakers are picked again with several writes on their way. As each shows,
/// AudioSync's gain takes only what is still missing of the last.
// covers: S525, S528
#[test]
fn speakers_picked_again_between_two_writes_play_at_the_level_of_the_last() {
    let source = SourceId::App { root_pid: 4242 };
    for untagged in [false, true] {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        headphones_in(&mut backend, &fake);
        backend.delay_volume_writes();
        for to in [60.0, 40.0, 30.0] {
            backend.set_master_volume(to);
            backend.apply_late_writes_to(HEADSET);
            backend.follow_volumes();
        }
        near(level(&mut backend, SPEAKERS), 0.5);
        picks_the_default(&mut backend, &fake, SPEAKERS);
        let last = position_db(50.0) + position_db(30.0) - position_db(90.0);
        let mut waits = true;
        while waits {
            near(speakers_heard_db(&mut backend), last);
            waits = backend.apply_late_write();
            let untold = speakers_heard_db(&mut backend);
            assert!(
                untold <= last + STEP_DB,
                "{untold} dB, not {last}, {untagged}"
            );
            backend.follow_volumes();
        }
        assert_the_row_is_whole(&backend, &format!("untagged {untagged}"));
    }
}

/// As in random order 973: headphones left before their user's last move of Master shows are muted with the
/// speakers, and picked and pulled before that shows too. No level was written there that they could lack.
// covers: S526, S528
#[test]
fn headphones_pulled_before_a_mute_alone_shows_keep_their_row() {
    for (source, untagged) in ways() {
        let case = format!("{source:?}, {untagged}");
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_enabled(HEADSET, true).unwrap();
        backend.set_output_volume(HEADSET, 100.0);
        make_default(&mut backend, &fake, HEADSET);
        passes(&mut backend, Duration::from_secs(6));
        backend.set_master_volume(16.0);
        all_show(&mut backend);
        backend.delay_volume_writes();
        backend.set_master_volume(92.0);
        picks_the_default(&mut backend, &fake, SPEAKERS);
        while backend.apply_late_write() {
            backend.follow_volumes();
        }
        backend.mute_master(true);
        picks_the_default(&mut backend, &fake, HEADSET);
        let (at, muted) = volume(&mut backend, HEADSET);
        assert!((at - 0.92).abs() < 0.001 && !muted, "{at}, {muted}, {case}");
        backend.disconnect_output(HEADSET);
        picks_the_default(&mut backend, &fake, SPEAKERS);
        backend.connect_output(HEADSET, "Headset");
        picks_the_default(&mut backend, &fake, HEADSET);
        lets_time_pass(&mut backend);
        let row = backend.policy.settings(HEADSET).volume;
        assert_eq!(row, 100.0, "{case}");
        backend.mute_master(false);
        all_show(&mut backend);
        near(heard_db(&mut backend, HEADSET), position_db(92.0));
    }
}

/// Master moved on them since that mute did write a level: left and picked once more before it shows, they
/// are no louder than beside the speakers.
// covers: S525, S528
#[test]
fn headphones_moved_after_a_mute_alone_are_no_louder_until_that_shows() {
    let source = SourceId::App { root_pid: 4242 };
    for untagged in [false, true] {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_enabled(HEADSET, true).unwrap();
        backend.set_output_volume(HEADSET, 100.0);
        make_default(&mut backend, &fake, HEADSET);
        passes(&mut backend, Duration::from_secs(6));
        backend.set_master_volume(90.0);
        all_show(&mut backend);
        make_default(&mut backend, &fake, SPEAKERS);
        backend.delay_volume_writes();
        backend.mute_master(true);
        backend.apply_late_writes_to(SPEAKERS);
        backend.follow_volumes();
        picks_the_default(&mut backend, &fake, HEADSET);
        backend.set_master_volume(30.0);
        backend.mute_output(SPEAKERS, false);
        backend.follow_volumes();
        picks_the_default(&mut backend, &fake, SPEAKERS);
        near(level(&mut backend, HEADSET), 0.9);
        let before = heard_db(&mut backend, HEADSET);
        near(before, position_db(30.0));
        picks_the_default(&mut backend, &fake, HEADSET);
        let mut waits = true;
        while waits {
            let heard = heard_db(&mut backend, HEADSET);
            assert!(
                heard <= before + STEP_DB,
                "from {before} to {heard} dB, untagged {untagged}"
            );
            waits = backend.apply_late_write();
            backend.follow_volumes();
        }
    }
}

/// As in random order 12476: the way down of muted speakers ends below their lowest level and shows only
/// once Master is at 0. Their row takes what that level leaves, and nothing of what it does.
// covers: S528
#[test]
fn speakers_whose_lowest_level_shows_under_a_silent_master_lose_only_the_rest() {
    let source = SourceId::App { root_pid: 4242 };
    for untagged in [false, true] {
        let (mut backend, fake) = speakers_at_50(&source, untagged);
        backend.set_master_volume(9.0);
        headphones_in(&mut backend, &fake);
        backend.mute_output(SPEAKERS, true);
        all_show(&mut backend);
        backend.refuse_mute_writes_to(SPEAKERS, true);
        backend.delay_volume_writes();
        backend.set_master_volume(40.0);
        backend.apply_late_writes_to(HEADSET);
        backend.follow_volumes();
        near(level(&mut backend, SPEAKERS), 0.09);
        backend.set_master_volume(0.0);
        all_show(&mut backend);
        let lowest = position_db(level(&mut backend, SPEAKERS) * 100.0);
        near(lowest, -65.25);
        headphones_out(&mut backend, &fake);
        let row = backend.policy.settings(SPEAKERS).volume;
        let rest = position_db(9.0) + way_to_40() - lowest;
        assert_eq!(row, follower_row(100.0, rest), "untagged {untagged}");
    }
}

/// The settings file couldn't be read at the start and is read once the speakers play on beside the
/// headphones: what their user set since counts, but not a level AudioSync had left there.
// covers: S527, S529
#[test]
fn a_settings_file_read_late_leaves_the_speakers_at_the_level_set_since() {
    let file = |lowered| StoredMaster {
        output: Some(HEADSET.to_owned()),
        system_volume: true,
        position: 0.9,
        db: Some(position_db(90.0)),
        gain_db: Some(position_db(90.0)),
        folded: [SPEAKERS.to_owned(), HEADSET.to_owned()].into(),
        followers: [(
            SPEAKERS.to_owned(),
            StoredFollower {
                position: 0.7,
                db: Some(position_db(70.0)),
                gain_db: Some(position_db(90.0)),
                lowered,
                ..StoredFollower::default()
            },
        )]
        .into(),
        ..StoredMaster::default()
    };
    for (source, untagged) in ways() {
        for (lowered, set, muted, own) in [
            (None, 0.3, false, 0.3),
            (Some((0.4, false)), 0.3, false, 0.3),
            (Some((0.4, false)), 0.4, true, 0.4),
            (Some((0.4, false)), 0.4, false, 0.7),
            (Some((0.4, true)), 0.4, true, 0.7),
        ] {
            let case = format!("{source:?}, {untagged}, {lowered:?}, {set}, {muted}");
            let (mut backend, fake) = speakers_at_50(&source, untagged);
            backend.set_master_volume(set * 100.0);
            backend.mute_master(muted);
            all_show(&mut backend);
            headphones_in(&mut backend, &fake);
            backend.set_stored_master(Some(file(lowered)));
            backend.restore_in_app_master(100.0);
            follow_default(&mut backend);
            all_show(&mut backend);
            let heard = speakers_heard_db(&mut backend);
            let most = position_db(own * 100.0);
            assert!(heard <= most + STEP_DB, "{heard:.2} dB, {case}");
            backend.stop();
            lets_time_pass(&mut backend);
            let (level, mute) = volume(&mut backend, SPEAKERS);
            assert!((f64::from(level) - own).abs() < 0.01, "{level}, {case}");
            assert_eq!(mute, muted && own == set, "{case}");
        }
    }
}

/// Speakers folded by a version that kept no level for them read 90 % while a start gives them the 70 %
/// their user had them at.
// covers: S529, S472, S525
#[test]
fn speakers_with_no_level_kept_go_down_from_the_one_a_start_is_giving_them() {
    for untagged in [false, true] {
        let mut backend = backend(untagged);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.8);
        backend.set_default_output(HEADSET);
        backend.set_output_level(SPEAKERS, 0.9);
        let gain = Some(position_db(80.0));
        backend.set_stored_master(Some(StoredMaster {
            output: Some(HEADSET.to_owned()),
            system_volume: true,
            position: 0.8,
            db: gain,
            gain_db: gain,
            folded: [SPEAKERS.to_owned(), HEADSET.to_owned()].into(),
            ..StoredMaster::default()
        }));
        backend.set_local_volumes(LocalVolumes {
            remembered: [(SPEAKERS.to_owned(), 0.7)].into(),
            left: [(SPEAKERS.to_owned(), f64::from(0.9_f32))].into(),
            ..LocalVolumes::default()
        });
        backend.list_outputs().unwrap();
        // Told only after the start, the 90 % set above would be a level its user gave there.
        follow_default(&mut backend);
        backend.delay_volume_writes();
        backend.start(&SourceId::WholeSystem).unwrap();
        follow_default(&mut backend);
        let most = position_db(70.0) + gain_db(&backend, DESK);
        let mut waits = true;
        while waits {
            let heard = speakers_heard_db(&mut backend);
            assert!(heard <= most + STEP_DB, "{heard}, not {most}, {untagged}");
            waits = backend.apply_late_write();
            backend.follow_volumes();
        }
        lets_time_pass(&mut backend);
        let heard = speakers_heard_db(&mut backend);
        assert!((most - heard).abs() < FOLD_STEP_DB, "{heard}, {untagged}");
        backend.set_master_volume(100.0);
        lets_time_pass(&mut backend);
        near(level(&mut backend, SPEAKERS), 0.7);
        backend.stop();
        lets_time_pass(&mut backend);
        near(level(&mut backend, SPEAKERS), 0.9);
    }
}

/// Down with Master as far as they go, the speakers are at 0 once the headphones are out, or at 1 on
/// Linux, where their user takes them to 0.
// covers: S493, S529
#[test]
fn unmuting_speakers_at_0_gives_the_level_last_set_on_them_beside_the_headphones() {
    for (source, untagged) in ways() {
        for own in [0.2, 0.03] {
            let case = format!("{source:?}, {untagged}, {own}");
            let (mut backend, fake) = speakers_at_50(&source, untagged);
            backend.lower_the_lowest_volume(if untagged { -120.0 } else { -150.0 });
            headphones_in(&mut backend, &fake);
            backend.set_output_level(SPEAKERS, own);
            backend.follow_volumes();
            all_show(&mut backend);
            backend.set_master_volume(1.0);
            all_show(&mut backend);
            headphones_out(&mut backend, &fake);
            let back = level(&mut backend, SPEAKERS);
            assert!(back < 0.011, "{back}, {case}");
            if untagged {
                backend.set_master_volume(0.0);
                all_show(&mut backend);
            }
            backend.mute_master(false);
            all_show(&mut backend);
            let now = level(&mut backend, SPEAKERS);
            assert!((now - f64::from(own)).abs() < 0.005, "{now}, {case}");
        }
    }
}

/// PipeWire's writes show later: the headphones may be out before the last one.
// covers: S529, S525
#[test]
fn a_write_that_shows_after_that_speaker_is_the_default_again_moves_no_speaker() {
    for source in [SourceId::WholeSystem, SourceId::App { root_pid: 4242 }] {
        let (mut backend, fake) = speakers_at_50(&source, true);
        headphones_in(&mut backend, &fake);
        backend.delay_volume_writes();
        backend.set_master_volume(40.0);
        backend.apply_late_writes_to(HEADSET);
        backend.follow_volumes();
        let desk = gain_db(&backend, DESK);
        backend.disconnect_output(HEADSET);
        backend.set_default_output(SPEAKERS);
        {
            let mut fake = fake.0.borrow_mut();
            fake.console = Some(SPEAKERS.to_owned());
            fake.multimedia = Some(SPEAKERS.to_owned());
        }
        follow_default(&mut backend);
        near(gain_db(&backend, DESK), desk);
        all_show(&mut backend);
        near(gain_db(&backend, DESK), desk);
        near(
            speakers_heard_db(&mut backend),
            position_db(50.0) + way_to_40(),
        );
    }
}

/// A headset's call mode on Linux has a level of its own: a row folded into
/// it would leave the stereo sink at full row after the call.
// covers: S512, S502
#[test]
fn a_default_headset_met_in_a_call_is_folded_at_the_next_start_after_it() {
    let (mut backend, fake, _) = started();
    backend.set_master_volume(50.0);
    let desk = gain_db(&backend, DESK);
    backend.stop();
    backend.connect_output(HEADSET, "Headset");
    backend.poll();
    backend.set_output_enabled(HEADSET, true).unwrap();
    backend.set_output_volume(HEADSET, 40.0);
    backend.enter_call_mode(HEADSET, 0.9);
    backend.set_default_output(HEADSET);
    {
        let mut fake = fake.0.borrow_mut();
        fake.console = Some(HEADSET.to_owned());
        fake.multimedia = Some(HEADSET.to_owned());
    }
    follow_default(&mut backend);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    near(level(&mut backend, HEADSET), 0.9);
    near(gain_db(&backend, DESK), desk);

    // As loud after the call as at row 40 with the master at 50.
    backend.leave_call_mode(HEADSET, 0.6);
    backend.poll();
    near(level(&mut backend, HEADSET), 0.6);
    near(gain_db(&backend, HEADSET), row_db(40.0, position_db(50.0)));
    near(gain_db(&backend, DESK), desk);

    backend.stop();
    backend.poll();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    assert_eq!(backend.policy.settings(HEADSET).volume, 100.0);
    let before = position_db(60.0) + row_db(40.0, position_db(50.0));
    let now = position_db(level(&mut backend, HEADSET) * 100.0) + gain_db(&backend, HEADSET);
    assert!(
        now <= before + 0.01 && now > before - 0.76,
        "{now} {before}"
    );
    near(gain_db(&backend, DESK), desk);
}

/// A headset that is the default output at 30 % and has streamed once.
fn streamed_on_a_headset(stand_in: bool) -> MockBackend {
    let mut backend = backend(true);
    backend.connect_output(HEADSET, "Headset");
    headset_port(&mut backend, JACKS[0]);
    backend.set_default_output(HEADSET);
    backend.set_output_level(HEADSET, 0.3);
    if stand_in {
        let (fake, _) = with_stand_in(&mut backend);
        let mut fake = fake.0.borrow_mut();
        fake.console = Some(HEADSET.to_owned());
        fake.multimedia = Some(HEADSET.to_owned());
    }
    backend.list_outputs().unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    near(
        gain_db(&backend, DESK),
        row_db(60.0, position_db(f64::from(0.3_f32) * 100.0)),
    );
    backend
}

/// Has the headset play through port `factor`.
fn headset_port(backend: &mut MockBackend, factor: u32) {
    backend.set_output_traits(
        HEADSET,
        DeviceTraits {
            form_factor: Some(factor),
            ..DeviceTraits::default()
        },
    );
}

/// The call's level is the system's own, no move of the user's.
// covers: S512, S506
#[test]
fn a_start_in_a_call_keeps_the_others_at_their_last_gain() {
    for stand_in in [false, true] {
        for call in [1.0, 0.1] {
            let case = format!("stand-in {stand_in}, call at {call}");
            let mut backend = streamed_on_a_headset(stand_in);
            let heard = gain_db(&backend, DESK);
            for in_call in [true, false] {
                backend.stop();
                backend.poll();
                if in_call {
                    backend.enter_call_mode(HEADSET, call);
                } else {
                    backend.leave_call_mode(HEADSET, 0.3);
                }
                backend.follow_volumes();
                backend.start(&SourceId::WholeSystem).unwrap();
                backend.poll();
                let now = gain_db(&backend, DESK);
                assert!(
                    (now - heard).abs() < 0.02,
                    "{case}, in it {in_call}: {now} and {heard}"
                );
                let own = if in_call { call } else { 0.3 };
                near(level(&mut backend, HEADSET), f64::from(own));
            }
        }
    }
}

/// The headset's modes may be a port each, which changes before the volume
/// or after it.
// covers: S512, S506
#[test]
fn a_call_while_the_headset_streams_moves_no_other_speaker() {
    for stand_in in [false, true] {
        for ports in [&[false][..], &[true, false], &[false, true]] {
            for call in [1.0, 0.1] {
                let case = format!("stand-in {stand_in}, ports {ports:?}, call at {call}");
                let mut backend = streamed_on_a_headset(stand_in);
                let heard = gain_db(&backend, DESK);
                for in_call in [true, false] {
                    for port in ports {
                        if *port {
                            headset_port(&mut backend, JACKS[usize::from(in_call)]);
                        } else if in_call {
                            backend.enter_call_mode(HEADSET, call);
                        } else {
                            backend.leave_call_mode(HEADSET, 0.3);
                        }
                        backend.follow_volumes();
                        let now = gain_db(&backend, DESK);
                        assert!(
                            (now - heard).abs() < 0.02,
                            "{case}, in it {in_call}: {now} and {heard}"
                        );
                    }
                }
                near(backend.master_volume(), 30.0);
            }
        }
    }
}

/// Until the write shows, the headset still reads the call's own level.
// covers: S512, S496
#[test]
fn a_move_of_the_master_in_a_call_never_raises_the_others_first() {
    for stand_in in [false, true] {
        let mut backend = streamed_on_a_headset(stand_in);
        let heard = gain_db(&backend, DESK);
        backend.enter_call_mode(HEADSET, 1.0);
        backend.follow_volumes();
        backend.delay_volume_writes();
        backend.set_master_volume(20.0);
        near(gain_db(&backend, DESK), heard);
        while backend.apply_late_write() {
            backend.follow_volumes();
        }
        near(gain_db(&backend, DESK), row_db(60.0, position_db(20.0)));
    }
}

/// The speakers were muted before the default went to the headset, so the
/// others wait for the user's next move, which a call isn't.
// covers: S512, S506
#[test]
fn a_stop_in_a_call_ends_no_wait_a_muted_output_left() {
    for stand_in in [false, true] {
        for starts_in_call in [false, true] {
            let case = format!("stand-in {stand_in}, starts in the call {starts_in_call}");
            let mut backend = backend(false);
            backend.connect_output(HEADSET, "Headset");
            backend.set_output_level(HEADSET, 0.3);
            let fakes = stand_in.then(|| with_stand_in(&mut backend));
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            silence(&mut backend, if stand_in { CABLE } else { SPEAKERS }, true);
            backend.set_default_output(HEADSET);
            if let Some((fake, _)) = &fakes {
                let mut fake = fake.0.borrow_mut();
                fake.console = Some(HEADSET.to_owned());
                fake.multimedia = Some(HEADSET.to_owned());
            }
            follow_default(&mut backend);
            assert_eq!(gain_of(&backend, DESK), Some(0.0), "{case}");

            backend.enter_call_mode(HEADSET, 1.0);
            backend.follow_volumes();
            backend.stop();
            backend.poll();
            if starts_in_call {
                backend.start(&SourceId::WholeSystem).unwrap();
                backend.poll();
                assert_eq!(gain_of(&backend, DESK), Some(0.0), "{case}");
                backend.stop();
                backend.poll();
            }
            // Quit in the call and opened after it.
            let mut next = relaunched(&mut backend, HEADSET, None);
            next.set_output_level(HEADSET, 0.3);
            next.list_outputs().unwrap();
            next.poll();
            backend.leave_call_mode(HEADSET, 0.3);
            for backend in [&mut backend, &mut next] {
                backend.follow_volumes();
                backend.start(&SourceId::WholeSystem).unwrap();
                backend.poll();
                assert_eq!(gain_of(backend, DESK), Some(0.0), "{case}");
                backend.set_master_volume(40.0);
                assert!(gain_of(backend, DESK).unwrap() > 0.0, "{case}");
            }
        }
    }
}

/// The headset is muted as a call begins, and the sink of the call isn't.
// covers: S512, S499
#[test]
fn a_start_in_a_call_keeps_the_others_muted_with_the_headset() {
    for stand_in in [false, true] {
        let mut backend = streamed_on_a_headset(stand_in);
        silence(&mut backend, if stand_in { CABLE } else { HEADSET }, true);
        backend.hold_ui_loop(LATE_WRITE * 2);
        backend.follow_volumes();
        backend.enter_call_mode(HEADSET, 1.0);
        backend.follow_volumes();
        backend.stop();
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        assert_eq!(gain_of(&backend, DESK), Some(0.0), "stand-in {stand_in}");
    }
}

/// The headset was at 0 as the call began, whose sink may be another port.
// covers: S512, S493
#[test]
fn unmuting_after_a_call_never_brings_back_the_calls_level() {
    for stand_in in [false, true] {
        for own_port in [false, true] {
            let case = format!("stand-in {stand_in}, own port {own_port}");
            let mut backend = streamed_on_a_headset(stand_in);
            silence(&mut backend, if stand_in { CABLE } else { HEADSET }, false);
            backend.hold_ui_loop(LATE_WRITE * 2);
            backend.follow_volumes();
            headset_port(&mut backend, JACKS[usize::from(own_port)]);
            backend.enter_call_mode(HEADSET, 1.0);
            backend.follow_volumes();
            backend.stop();
            backend.poll();
            let last = backend.stored_master().unwrap().unmute.last.unwrap();
            assert!((last - 30.0).abs() < 0.02, "{case}: {last}");
            headset_port(&mut backend, JACKS[0]);
            backend.leave_call_mode(HEADSET, 0.0);
            backend.follow_volumes();
            backend.mute_master(false);
            let now = level(&mut backend, HEADSET);
            assert!((now - 0.3).abs() < 0.001, "{case}: {now}");
        }
    }
}

// covers: S512, S493, S505
#[test]
fn unmuting_in_a_session_started_in_a_call_brings_back_its_own_level() {
    let mut backend = streamed_on_a_headset(true);
    backend.enter_call_mode(HEADSET, 1.0);
    backend.follow_volumes();
    backend.stop();
    backend.poll();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.set_master_volume(20.0);
    backend.set_master_volume(0.0);
    backend.mute_master(false);
    near(backend.master_volume(), 20.0);
}

/// The others play at 0 dB beside a headset at 30 %, and stop in a call.
// covers: S512, S503
#[test]
fn an_output_first_met_in_a_call_gets_its_row_from_the_others_last_gain() {
    let mut backend = backend(true);
    backend.set_output_level(SPEAKERS, 1.0);
    backend.connect_output(HEADSET, "Headset");
    backend.set_output_level(HEADSET, 0.3);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.set_default_output(HEADSET);
    follow_default(&mut backend);
    near(gain_db(&backend, DESK), row_db(60.0, 0.0));
    backend.enter_call_mode(HEADSET, 0.4);
    backend.follow_volumes();
    backend.stop();
    backend.poll();
    backend.connect_output("kitchen", "Kitchen");
    backend.poll();
    backend.set_output_enabled("kitchen", true).unwrap();
    near(backend.policy.settings("kitchen").volume, 60.0);
}

/// The call was turned down in the system, which the master doesn't follow.
// covers: S512, S499
#[test]
fn a_mute_in_a_call_leaves_the_calls_level_as_it_is() {
    for stand_in in [false, true] {
        for streams in [true, false] {
            let case = format!("stand-in {stand_in}, streams {streams}");
            let mut backend = streamed_on_a_headset(stand_in);
            backend.enter_call_mode(HEADSET, 1.0);
            backend.follow_volumes();
            if !streams {
                backend.stop();
                backend.poll();
            }
            backend.set_output_level(HEADSET, 0.1);
            backend.follow_volumes();
            for muted in [true, false] {
                backend.mute_master(muted);
                backend.follow_volumes();
                assert_eq!(volume(&mut backend, HEADSET), (0.1, muted), "{case}");
            }
        }
    }
}

/// The mute was asked of the call's sink, at the call's level, and that sink
/// is gone before the write had its time.
// covers: S512, S493
#[test]
fn a_mute_right_before_a_call_ends_leaves_no_level_of_the_call_to_unmute_to() {
    let mut backend = streamed_on_a_headset(false);
    silence(&mut backend, HEADSET, false);
    backend.enter_call_mode(HEADSET, 1.0);
    backend.follow_volumes();
    backend.stop();
    backend.poll();
    backend.mute_master(true);
    backend.leave_call_mode(HEADSET, 0.0);
    backend.follow_volumes();
    backend.hold_ui_loop(LATE_WRITE * 2);
    backend.follow_volumes();
    backend.mute_master(false);
    near(level(&mut backend, HEADSET), 0.3);
}

// covers: S506
#[test]
fn leaving_an_output_at_0_holds_the_others_silent_until_the_next_move() {
    let (mut backend, fake, _) = started();
    backend.set_master_volume(50.0);
    let heard = gain_db(&backend, DESK);
    backend.set_master_volume(0.0);
    assert_eq!(backend.master_view().silence, MasterSilence::Zero);
    backend.connect_output(HEADSET, "Headset");
    backend.set_output_level(HEADSET, 0.6);
    backend.set_default_output(HEADSET);
    {
        let mut fake = fake.0.borrow_mut();
        fake.console = Some(HEADSET.to_owned());
        fake.multimedia = Some(HEADSET.to_owned());
    }
    follow_default(&mut backend);
    assert_eq!(gain_of(&backend, DESK), Some(0.0));
    assert_eq!(backend.master_view().silence, MasterSilence::Held);
    backend.set_output_level(HEADSET, 0.58);
    backend.follow_volumes();
    assert_eq!(backend.master_view().silence, MasterSilence::None);
    assert!(gain_db(&backend, DESK) <= heard + 0.01);
    assert!(gain_db(&backend, DESK) > heard - 3.0);
}

// covers: S503
#[test]
fn an_output_switched_on_for_the_first_time_is_as_loud_as_row_60_at_the_top() {
    let (mut backend, _, _) = started();
    backend.connect_output(HEADSET, "Headset");
    backend.poll();
    // -6 dB leaves room on the row, -30 dB doesn't.
    backend.set_master_volume(100.0 * 10f64.powf(-0.1));
    backend.set_output_enabled(HEADSET, true).unwrap();
    near(gain_db(&backend, HEADSET), row_db(60.0, 0.0));
    let row = backend.policy.settings(HEADSET).volume;
    backend.set_output_enabled(HEADSET, false).unwrap();
    backend.set_master_volume(50.0);
    backend.set_output_enabled(HEADSET, true).unwrap();
    assert_eq!(backend.policy.settings(HEADSET).volume, row, "met already");
}

// covers: S498, S505
#[test]
fn a_speaker_that_refuses_the_write_gets_the_stand_ins_slider_as_a_gain_on_every_speaker() {
    let mut backend = updated(50.0);
    let _fakes = with_stand_in(&mut backend);
    backend.hide_output_volume(SPEAKERS);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    near(level(&mut backend, CABLE), 0.5);
    near(backend.master_volume(), 50.0);
    for id in [SPEAKERS, DESK] {
        near(gain_db(&backend, id), row_db(60.0, position_db(50.0)));
    }
    backend.set_output_level(CABLE, 0.3);
    backend.follow_volumes();
    near(backend.master_volume(), 30.0);
    for id in [SPEAKERS, DESK] {
        near(gain_db(&backend, id), row_db(60.0, position_db(30.0)));
    }
    backend.mute_output(CABLE, true);
    backend.follow_volumes();
    for id in [SPEAKERS, DESK] {
        assert_eq!(gain_of(&backend, id), Some(0.0));
    }
    assert_eq!(backend.master_view().output, None);
}

// covers: S503, S505
#[test]
fn an_output_first_met_under_the_stand_ins_gain_starts_at_row_60_as_on_the_mac() {
    let mut backend = updated(50.0);
    let _fakes = with_stand_in(&mut backend);
    backend.hide_output_volume(SPEAKERS);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    near(backend.master_volume(), 50.0);
    backend.connect_output(HEADSET, "Headset");
    backend.poll();
    backend.set_output_enabled(HEADSET, true).unwrap();
    near(backend.policy.settings(HEADSET).volume, 60.0);
    near(gain_db(&backend, HEADSET), row_db(60.0, position_db(50.0)));
}

// covers: S503, S505
#[test]
fn an_output_first_met_under_a_silent_stand_in_or_without_one_starts_at_row_60() {
    // (stand-in, silenced muted or at 0)
    for (stand_in, silenced) in [(true, Some(false)), (true, Some(true)), (false, None)] {
        let case = format!("stand-in {stand_in}, silenced {silenced:?}");
        let mut backend = updated(50.0);
        let _fakes = stand_in.then(|| with_stand_in(&mut backend));
        backend.hide_output_volume(SPEAKERS);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        if let Some(muted) = silenced {
            silence(&mut backend, CABLE, muted);
        }
        backend.connect_output(HEADSET, "Headset");
        backend.poll();
        backend.set_output_enabled(HEADSET, true).unwrap();
        let row = backend.policy.settings(HEADSET).volume;
        assert!((row - 60.0).abs() < 0.02, "{case}: {row}");
    }
}

// covers: S503, S505
#[test]
fn a_fresh_installs_first_default_output_without_a_readable_volume_keeps_row_60() {
    for stand_in in [true, false] {
        let mut backend = backend(false);
        let _fakes = stand_in.then(|| with_stand_in(&mut backend));
        backend.hide_output_volume(SPEAKERS);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        let row = backend.policy.settings(SPEAKERS).volume;
        assert!((row - 60.0).abs() < 0.02, "stand-in {stand_in}: {row}");
    }
}

/// The computer as the user leaves it on its slider: muted, or at 0.
fn silence(backend: &mut MockBackend, id: &str, muted: bool) {
    if muted {
        backend.mute_output(id, true);
    } else {
        backend.set_output_level(id, 0.0);
    }
    backend.follow_volumes();
}

fn replug_speakers(backend: &mut MockBackend) {
    backend.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
    follow_default(backend);
}

// covers: S505, S506
#[test]
fn a_silent_computer_stays_silent_when_its_speaker_is_unplugged_and_comes_back() {
    for untagged in [false, true] {
        for muted in [true, false] {
            let mut backend = backend(untagged);
            let _fakes = with_stand_in(&mut backend);
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            let heard = gain_db(&backend, DESK);
            silence(&mut backend, CABLE, muted);
            backend.disconnect_output(SPEAKERS);
            follow_default(&mut backend);
            assert_eq!(gain_of(&backend, DESK), Some(0.0), "muted {muted}");
            assert_eq!(volume(&mut backend, CABLE).1, muted);
            replug_speakers(&mut backend);
            assert_eq!(gain_of(&backend, DESK), Some(0.0), "muted {muted}");
            assert_eq!(volume(&mut backend, SPEAKERS).1, muted);
            if muted {
                backend.mute_output(CABLE, false);
                backend.follow_volumes();
                near(gain_db(&backend, DESK), heard);
            }
        }
    }
}

// covers: S506
#[test]
fn a_computer_silenced_while_its_speaker_is_unplugged_keeps_the_others_silent_once_it_is_back() {
    for muted in [true, false] {
        let (mut backend, ..) = started();
        let heard = gain_db(&backend, DESK);
        backend.disconnect_output(SPEAKERS);
        follow_default(&mut backend);
        near(gain_db(&backend, DESK), heard);
        silence(&mut backend, CABLE, muted);
        assert_eq!(gain_of(&backend, DESK), Some(0.0), "muted {muted}");
        replug_speakers(&mut backend);
        assert_eq!(volume(&mut backend, SPEAKERS), (0.7, false));
        assert_eq!(volume(&mut backend, CABLE), (0.7, false));
        assert_eq!(gain_of(&backend, DESK), Some(0.0), "muted {muted}");
        assert_eq!(backend.master_view().silence, MasterSilence::Held);
        backend.set_output_level(CABLE, 0.4);
        backend.follow_volumes();
        near(
            gain_db(&backend, DESK),
            heard + position_db(40.0) - position_db(70.0),
        );
    }
}

// covers: S469, S494, S497
#[test]
fn a_default_output_unplugged_in_a_stream_comes_back_at_the_level_the_user_chose_last() {
    // Played at 80 % through AudioSync before it was the default output.
    let played = LocalVolumes {
        remembered: [(SPEAKERS.to_owned(), 0.8)].into(),
        left: [(SPEAKERS.to_owned(), f64::from(0.3_f32))].into(),
        ..LocalVolumes::default()
    };
    for untagged in [false, true] {
        for (moved, muted) in [(None, false), (Some(50.0), false), (Some(50.0), true)] {
            for quits in [false, true] {
                let mut backend = backend(untagged);
                let (fake, _store) = with_stand_in(&mut backend);
                backend.connect_output(HEADSET, "Headset");
                backend.set_output_level(SPEAKERS, 0.3);
                backend.set_local_volumes(played.clone());
                backend.list_outputs().unwrap();
                backend.start(&SourceId::WholeSystem).unwrap();
                backend.poll();
                if let Some(to) = moved {
                    backend.set_master_volume(to);
                    backend.set_output_volume(SPEAKERS, 80.0);
                }
                if muted {
                    backend.mute_master(true);
                }
                backend.follow_volumes();
                backend.disconnect_output(SPEAKERS);
                fake.0
                    .borrow_mut()
                    .endpoints
                    .retain(|output| output.id != SPEAKERS);
                follow_default(&mut backend);
                backend.set_master_volume(90.0);
                if quits {
                    backend.shut_down();
                } else {
                    backend.stop();
                }
                assert_eq!(fake.0.borrow().console.as_deref(), Some(HEADSET));
                backend.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
                if !quits {
                    picks_default(&mut backend, Some(&fake), SPEAKERS);
                }
                let (level, mute) = volume(&mut backend, SPEAKERS);
                let chosen = moved.unwrap_or(30.0) / 100.0;
                assert!(
                    (f64::from(level) - chosen).abs() < 0.01 && mute == muted,
                    "untagged {untagged}, master {moved:?}, quits {quits}: {level}, muted {mute}"
                );
            }
        }
    }
}

// covers: S499, S506
#[test]
fn a_muted_default_output_that_goes_keeps_the_others_silent_until_the_next_move() {
    for stand_in in [true, false] {
        for streams in [true, false] {
            let mut backend = backend(false);
            backend.connect_output(HEADSET, "Headset");
            backend.set_output_level(HEADSET, 0.5);
            let fakes = stand_in.then(|| with_stand_in(&mut backend));
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            let heard = gain_db(&backend, DESK);
            if !streams {
                backend.stop();
            }
            let shown = if stand_in && streams { CABLE } else { SPEAKERS };
            silence(&mut backend, shown, true);
            backend.disconnect_output(SPEAKERS);
            backend.set_default_output(HEADSET);
            if let Some((fake, _)) = &fakes {
                fake.0.borrow_mut().console = Some(HEADSET.to_owned());
            }
            follow_default(&mut backend);
            if !streams {
                backend.start(&SourceId::WholeSystem).unwrap();
                backend.poll();
            }
            let case = format!("stand-in {stand_in}, streams {streams}");
            assert_eq!(gain_of(&backend, DESK), Some(0.0), "{case}");
            assert_eq!(volume(&mut backend, HEADSET), (0.5, false), "{case}");
            assert_eq!(backend.master_view().silence, MasterSilence::Held);
            backend.stop();
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            assert_eq!(gain_of(&backend, DESK), Some(0.0), "{case}");
            backend.set_master_volume(40.0);
            near(
                gain_db(&backend, DESK),
                heard + position_db(40.0) - position_db(50.0),
            );
        }
    }
}

// covers: S506
#[test]
fn a_move_while_nothing_streams_ends_the_wait_a_muted_output_left() {
    let mut backend = backend(false);
    backend.connect_output(HEADSET, "Headset");
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.stop();
    silence(&mut backend, SPEAKERS, true);
    backend.set_default_output(HEADSET);
    follow_default(&mut backend);
    backend.set_output_level(HEADSET, 0.4);
    backend.follow_volumes();
    backend.start(&SourceId::WholeSystem).unwrap();
    assert!(gain_of(&backend, DESK).unwrap() > 0.0);
}

/// Turned down after a stop, with another output in between, and unplugged
/// before the unmute.
// covers: S506
#[test]
fn a_muted_output_turned_down_leaves_the_others_no_louder_once_it_is_unplugged() {
    let mut wrong = Vec::new();
    for (untagged, stand_in) in [(false, true), (false, false), (true, true), (true, false)] {
        let mut backend = backend(untagged);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.5);
        backend.list_outputs().unwrap();
        let _switch = stand_in.then(|| with_stand_in(&mut backend));
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        let heard = gain_db(&backend, DESK);
        backend.stop();
        backend.mute_output(SPEAKERS, true);
        backend.set_output_level(SPEAKERS, 0.2);
        backend.follow_volumes();
        for id in [HEADSET, SPEAKERS] {
            backend.set_default_output(id);
            follow_default(&mut backend);
        }
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.disconnect_output(SPEAKERS);
        if !stand_in {
            backend.set_default_output(HEADSET);
        }
        follow_default(&mut backend);
        assert_eq!(gain_of(&backend, DESK), Some(0.0));
        let mut chosen = heard + position_db(20.0) - position_db(70.0);
        if stand_in {
            backend.mute_output(CABLE, false);
        } else {
            backend.set_output_level(HEADSET, 0.4);
            chosen += position_db(40.0) - position_db(50.0);
        }
        backend.follow_volumes();
        let plays = gain_db(&backend, DESK);
        if (plays - chosen).abs() >= 0.02 {
            wrong.push((untagged, stand_in, plays, chosen));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

// covers: S506
#[test]
fn an_unmuted_jack_on_a_muted_output_keeps_the_others_silent() {
    for streams in [true, false] {
        for mute_first in [true, false] {
            let mut backend = backend(false);
            plug(&mut backend, form_factor::SPEAKERS);
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            if !streams {
                backend.stop();
            }
            silence(&mut backend, SPEAKERS, true);
            if mute_first {
                backend.mute_output(SPEAKERS, false);
                backend.follow_volumes();
                plug(&mut backend, form_factor::HEADPHONES);
            } else {
                plug(&mut backend, form_factor::HEADPHONES);
                backend.follow_volumes();
                backend.mute_output(SPEAKERS, false);
            }
            backend.follow_volumes();
            if !streams {
                backend.start(&SourceId::WholeSystem).unwrap();
            }
            let case = format!("streams {streams}, mute first {mute_first}");
            assert_eq!(gain_of(&backend, DESK), Some(0.0), "{case}");
            assert_eq!(volume(&mut backend, SPEAKERS), (0.7, false), "{case}");
            backend.set_master_volume(40.0);
            assert!(gain_of(&backend, DESK).unwrap() > 0.0, "{case}");
        }
    }
}

// covers: S499
#[test]
fn a_mute_that_doesnt_read_for_a_moment_still_counts() {
    let mut backend = backend(false);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    silence(&mut backend, SPEAKERS, true);
    backend.hide_mutes(true);
    backend.set_output_level(SPEAKERS, 0.6);
    backend.follow_volumes();
    near(backend.master_volume(), 60.0);
    assert_eq!(gain_of(&backend, DESK), Some(0.0));
    assert_eq!(backend.master_view().silence, MasterSilence::Muted);
    backend.hide_mutes(false);
    backend.mute_output(SPEAKERS, false);
    backend.follow_volumes();
    assert!(gain_of(&backend, DESK).unwrap() > 0.0);
}

// covers: S498, S505
#[test]
fn a_silent_speaker_that_refuses_the_start_write_keeps_the_others_silent() {
    for muted in [true, false] {
        for stand_in_refuses in [false, true] {
            let mut backend = backend(false);
            let _fakes = with_stand_in(&mut backend);
            silence(&mut backend, SPEAKERS, muted);
            backend.refuse_volume_writes_to(SPEAKERS, true);
            backend.refuse_volume_writes_to(CABLE, stand_in_refuses);
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            assert_eq!(gain_of(&backend, DESK), Some(0.0), "muted {muted}");
            if stand_in_refuses {
                assert_eq!(backend.master_view().silence, MasterSilence::Held);
            } else {
                assert_eq!(volume(&mut backend, CABLE).1, muted);
            }
            backend.set_master_volume(30.0);
            assert!(gain_of(&backend, DESK).unwrap() > 0.0);
        }
    }
}

// covers: S498
#[test]
fn a_write_refused_at_the_start_leaves_the_mirror_unused() {
    let mut backend = backend(false);
    let _fakes = with_stand_in(&mut backend);
    backend.refuse_volume_writes(Some(BackendError::DeviceBusy));
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    let view = backend.master_view();
    assert_eq!(view.output, None);
    assert!(!view.system, "the stand-in refuses too");
    near(backend.master_volume(), 100.0);
    near(level(&mut backend, SPEAKERS), 0.7);
}

// covers: S504
#[test]
fn one_app_and_no_stand_in_take_the_default_outputs_own_volume_and_write_nothing() {
    for source in [SourceId::WholeSystem, SourceId::App { root_pid: 4242 }] {
        let mut backend = backend(false);
        backend.add_app(4242, "player.exe");
        let before = backend.volume_record().writes().len();
        backend.start(&source).unwrap();
        backend.poll();
        near(backend.master_volume(), 70.0);
        near(gain_db(&backend, DESK), row_db(60.0, position_db(70.0)));
        let writes = backend.volume_record().writes().split_off(before);
        assert!(writes.is_empty(), "{writes:?}");
        backend.set_output_level(SPEAKERS, 0.35);
        backend.follow_volumes();
        near(backend.master_volume(), 35.0);
        near(gain_db(&backend, DESK), row_db(60.0, position_db(35.0)));
    }
}

// covers: S493
#[test]
fn the_master_shows_the_system_volume_while_nothing_streams() {
    let mut backend = backend(false);
    near(backend.master_volume(), 70.0);
    backend.set_output_level(SPEAKERS, 0.2);
    backend.follow_volumes();
    near(backend.master_volume(), 20.0);
    backend.set_master_volume(55.0);
    near(level(&mut backend, SPEAKERS), 0.55);
    let stored = StoredMaster {
        unmute: Default::default(),
        in_app: None,
        ..backend.stored_master().unwrap()
    };
    assert_eq!(
        stored,
        StoredMaster::default(),
        "nothing settles without a stream"
    );
}

// covers: S506
#[test]
fn a_default_changed_between_sessions_keeps_the_others_at_their_last_gain() {
    let (mut backend, fake, _) = started();
    backend.set_master_volume(50.0);
    let heard = gain_db(&backend, DESK);
    backend.stop();
    backend.poll();
    backend.connect_output(HEADSET, "Headset");
    backend.set_output_level(HEADSET, 0.8);
    backend.set_default_output(HEADSET);
    {
        let mut fake = fake.0.borrow_mut();
        fake.console = Some(HEADSET.to_owned());
        fake.multimedia = Some(HEADSET.to_owned());
    }
    backend.poll();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    near(level(&mut backend, HEADSET), 0.8);
    near(gain_db(&backend, DESK), heard);
}

// covers: S384, S502
#[test]
fn a_folded_default_output_listed_under_a_new_id_is_not_folded_again() {
    const MOVED: &str = "{0.0.0.00000000}.speakers-in-another-port";
    let mut backend = updated(50.0);
    let (fake, _store) = with_stand_in(&mut backend);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    let heard = gain_db(&backend, DESK);
    backend.stop();
    backend.poll();
    // The same device plugged into another port, whose own level is 100.
    backend.disconnect_output(SPEAKERS);
    backend.connect_output_as(MOVED, "Speakers", OutputKind::BuiltIn);
    backend.set_output_level(MOVED, 1.0);
    backend.set_default_output(MOVED);
    {
        let mut fake = fake.0.borrow_mut();
        let mut moved = fake.endpoints[0].clone();
        moved.id = MOVED.to_owned();
        fake.endpoints.retain(|candidate| candidate.id != SPEAKERS);
        fake.endpoints.push(moved);
        fake.console = Some(MOVED.to_owned());
        fake.multimedia = Some(MOVED.to_owned());
    }
    backend.list_outputs().unwrap();
    backend.move_output_settings(SPEAKERS, MOVED).unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    near(level(&mut backend, MOVED), 1.0);
    near(gain_db(&backend, DESK), heard);
}

// covers: S384, S506
#[test]
fn a_default_output_left_at_0_and_back_at_100_under_a_new_id_keeps_the_others_silent() {
    const MOVED: &str = "{0.0.0.00000000}.speakers-in-another-port";
    let mut backend = stopped_at_0();
    backend.disconnect_output(SPEAKERS);
    follow_default(&mut backend);
    backend.connect_output_as(MOVED, "Speakers", OutputKind::BuiltIn);
    backend.set_output_level(MOVED, 1.0);
    backend.set_default_output(MOVED);
    backend.list_outputs().unwrap();
    backend.move_output_settings(SPEAKERS, MOVED).unwrap();
    assert_eq!(others_after_a_start(backend), 0.0);
}

/// AudioSync's own master as the settings file gets it now.
fn for_older_versions(backend: &MockBackend) -> f64 {
    backend.stored_master().unwrap().in_app.unwrap()
}

// covers: S516
#[test]
fn an_older_version_finds_its_master_where_the_others_are_heard_now() {
    let mut backend = updated(50.0);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    near(for_older_versions(&backend), 50.0);
    for volume in [20.0, 5.0, 25.0] {
        backend.set_master_volume(volume);
        let there = position_db(for_older_versions(&backend));
        near(gain_db(&backend, DESK), row_db(60.0, there));
    }
    let heard = for_older_versions(&backend);
    silence(&mut backend, SPEAKERS, true);
    assert_eq!(for_older_versions(&backend), 0.0, "muted");
    backend.mute_output(SPEAKERS, false);
    follow_default(&mut backend);
    near(for_older_versions(&backend), heard);

    backend.stop();
    backend.poll();
    backend.set_output_level(SPEAKERS, 0.1);
    follow_default(&mut backend);
    let at_rest = for_older_versions(&backend);
    assert!(at_rest < heard, "{at_rest}, was {heard}");
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    near(gain_db(&backend, DESK), row_db(60.0, position_db(at_rest)));

    backend.hide_output_volume(SPEAKERS);
    follow_default(&mut backend);
    near(for_older_versions(&backend), at_rest);
}

// covers: S512, S516
#[test]
fn a_rest_in_a_call_raises_no_master_for_older_versions() {
    for stand_in in [false, true] {
        let mut backend = streamed_on_a_headset(stand_in);
        let heard = for_older_versions(&backend);
        backend.enter_call_mode(HEADSET, 1.0);
        backend.follow_volumes();
        backend.stop();
        backend.poll();
        near(for_older_versions(&backend), heard);
    }
}

// covers: S516
#[test]
fn a_launch_keeps_the_master_for_older_versions_until_it_reads_a_volume() {
    let mut backend = MockBackend::empty();
    backend.set_stored_master(Some(StoredMaster {
        output: Some(SPEAKERS.to_owned()),
        system_volume: true,
        gain_db: Some(position_db(50.0)),
        position: 0.5,
        in_app: Some(20.0),
        ..StoredMaster::default()
    }));
    // The volume went down after the last session.
    backend.restore_in_app_master(20.0);
    near(for_older_versions(&backend), 20.0);
}

// covers: S475
#[test]
fn a_test_copy_keeps_its_own_master_and_writes_no_system_volume() {
    let mut backend = MockBackend::empty();
    backend.leave_system_outputs();
    backend.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
    backend.read_decibels(false);
    backend.set_default_output(SPEAKERS);
    backend.set_output_enabled(SPEAKERS, true).unwrap();
    backend.list_outputs().unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.set_master_volume(40.0);
    near(gain_db(&backend, SPEAKERS), row_db(60.0, position_db(40.0)));
    assert!(backend.volume_record().writes().is_empty());
    near(master_for_gain(position_db(40.0)), backend.in_app_master());
}

// covers: S502
#[test]
fn a_fold_the_device_applies_late_moves_no_other_speaker() {
    for untagged in [false, true] {
        let mut backend = updated(50.0);
        backend.read_decibels(untagged);
        let heard = position_db(70.0) + row_db(60.0, position_db(50.0));
        let others = row_db(60.0, position_db(50.0));
        backend.delay_volume_writes();
        backend.start(&SourceId::WholeSystem).unwrap();
        near(gain_db(&backend, DESK), others);
        // A notification from before the write took.
        backend.notify_volume(SPEAKERS);
        backend.follow_volumes();
        near(gain_db(&backend, DESK), others);
        while backend.apply_late_write() {
            backend.follow_volumes();
            near(gain_db(&backend, DESK), others);
        }
        let own = position_db(level(&mut backend, SPEAKERS) * 100.0);
        near(
            backend.master_volume(),
            level(&mut backend, SPEAKERS) * 100.0,
        );
        let now = own + gain_db(&backend, SPEAKERS);
        assert!((now - heard).abs() < 0.8, "{now} and {heard}");
    }
}

/// How loud the speakers play their own row, with the computer's volume.
fn speakers_db(backend: &mut MockBackend) -> f64 {
    position_db(level(backend, SPEAKERS) * 100.0) + gain_db(backend, SPEAKERS)
}

/// The writes on their way show, and have had their time.
fn all_show(backend: &mut MockBackend) {
    while backend.apply_late_write() {
        backend.follow_volumes();
    }
    backend.hold_ui_loop(LATE_WRITE * 2);
    backend.follow_volumes();
}

// covers: S502
#[test]
fn a_row_set_before_the_fold_shows_stays_as_loud_as_the_user_has_it() {
    type Act = fn(&mut MockBackend);
    let acts: [(&str, Act); 6] = [
        ("nothing", |_| {}),
        ("down", |backend| {
            backend.set_output_volume(SPEAKERS, 10.0);
        }),
        ("down, then up", |backend| {
            backend.set_output_volume(SPEAKERS, 5.0);
            backend.set_output_volume(SPEAKERS, 25.0);
        }),
        ("to 0", |backend| {
            backend.set_output_volume(SPEAKERS, 0.0);
        }),
        ("down while muted", |backend| {
            backend.mute_master(true);
            backend.set_output_volume(SPEAKERS, 10.0);
            backend.mute_master(false);
        }),
        ("down, then a stop and a start", |backend| {
            backend.set_output_volume(SPEAKERS, 10.0);
            backend.stop();
            backend.start(&SourceId::WholeSystem).unwrap();
        }),
    ];
    for stand_in in [false, true] {
        for (act, run) in acts {
            let mut backend = updated(50.0);
            let _fakes = stand_in.then(|| with_stand_in(&mut backend));
            backend.delay_volume_writes();
            backend.start(&SourceId::WholeSystem).unwrap();
            let others = gain_db(&backend, DESK);
            run(&mut backend);
            let heard = speakers_db(&mut backend);
            all_show(&mut backend);
            assert!(level(&mut backend, SPEAKERS) < 0.3, "{act}");
            let now = speakers_db(&mut backend);
            let same = now == heard || (now - heard).abs() < 0.8;
            assert!(same, "{act}: {now} dB, not {heard}");
            let row = backend.policy.settings(SPEAKERS).volume;
            assert_eq!(row == 100.0, act == "nothing", "{act}: at {row}");
            near(gain_db(&backend, DESK), others);
        }
    }
}

// covers: S502, S506
#[test]
fn a_row_set_before_the_fold_shows_keeps_its_loudness_when_the_output_changes() {
    let mut backend = updated(50.0);
    backend.connect_output(HEADSET, "Headset");
    backend.set_output_level(HEADSET, 0.5);
    backend.list_outputs().unwrap();
    backend.delay_volume_writes();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.set_output_volume(SPEAKERS, 10.0);
    backend.set_default_output(HEADSET);
    follow_default(&mut backend);
    all_show(&mut backend);
    let row = backend.policy.settings(SPEAKERS).volume;
    assert!((33.0..35.0).contains(&row), "at {row}");
}

/// How loud output `id` plays its own row, with the computer's volume and
/// whatever the mute.
fn output_db(backend: &mut MockBackend, id: &str) -> f64 {
    let gain = gain_of(backend, id).map_or(0.0, f64::from);
    position_db(level(backend, id) * 100.0) + 20.0 * gain.log10()
}

/// How long the writes on their way take to show: at once, once they had
/// their time, and once a fold doesn't wait for them any more.
const SHOWS_AFTER: [&[Duration]; 3] = [
    &[],
    &[Duration::from_secs(1)],
    &[Duration::from_secs(1), Duration::from_secs(6)],
];

/// The silent endpoint shows its writes at once: one that shows later than
/// half a second counts as the user's move (S496).
fn stand_in_shows(backend: &mut MockBackend) {
    backend.apply_late_writes_to(CABLE);
    backend.follow_volumes();
}

/// The loudest output `id` plays until the writes on their way have shown.
fn loudest_until_shown(backend: &mut MockBackend, id: &str, waits: &[Duration]) -> f64 {
    let mut heard = vec![output_db(backend, id)];
    stand_in_shows(backend);
    for wait in waits {
        backend.hold_ui_loop(*wait);
        backend.follow_volumes();
        heard.push(output_db(backend, id));
        stand_in_shows(backend);
    }
    while backend.apply_late_write() {
        heard.push(output_db(backend, id));
        backend.follow_volumes();
        heard.push(output_db(backend, id));
        stand_in_shows(backend);
    }
    all_show(backend);
    heard.push(output_db(backend, id));
    heard.into_iter().fold(f64::NEG_INFINITY, f64::max)
}

fn picks_default(backend: &mut MockBackend, fake: Option<&Shared<Fake>>, id: &str) {
    backend.set_default_output(id);
    if let Some(fake) = fake {
        let mut fake = fake.0.borrow_mut();
        fake.console = Some(id.to_owned());
        fake.multimedia = Some(id.to_owned());
    }
    follow_default(backend);
}

// covers: S502
#[test]
fn a_speaker_that_plays_and_becomes_the_default_is_never_louder_before_its_fold_shows() {
    let mut wrong = Vec::new();
    for source in [SourceId::WholeSystem, SourceId::App { root_pid: 4242 }] {
        for untagged in [false, true] {
            for waits in SHOWS_AFTER {
                let mut backend = backend(untagged);
                backend.set_output_level(DESK, 0.8);
                backend.add_app(4242, "player.exe");
                backend.start(&source).unwrap();
                backend.poll();
                let before = output_db(&mut backend, DESK);
                backend.delay_volume_writes();
                picks_default(&mut backend, None, DESK);
                let loudest = loudest_until_shown(&mut backend, DESK, waits);
                let (now, after) = (level(&mut backend, DESK), output_db(&mut backend, DESK));
                let quiet = waits.len() < 2 && after < before - 0.8;
                if now > 0.5 || loudest > before + 0.02 || quiet {
                    wrong.push(format!(
                        "{source:?}, untagged {untagged}, shown after {waits:?}: {before:.2} dB, \
                         then up to {loudest:.2}, then {after:.2} at {now:.2}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// covers: S502
#[test]
fn the_first_start_plays_the_default_output_no_louder_before_its_fold_shows() {
    type Act = fn(&mut MockBackend, Option<&Shared<Fake>>);
    // What the user does meanwhile, and the volume it may take the output to.
    let acts: [(&str, f64, Act); 11] = [
        ("nothing", 0.0, |_, _| {}),
        ("the row down", 0.0, |backend, _| {
            backend.set_output_volume(SPEAKERS, 10.0);
        }),
        ("the row down, then up", 0.0, |backend, _| {
            backend.set_output_volume(SPEAKERS, 5.0);
            backend.set_output_volume(SPEAKERS, 25.0);
        }),
        ("a mute and an unmute", 0.0, |backend, _| {
            backend.mute_master(true);
            backend.follow_volumes();
            backend.mute_master(false);
        }),
        ("a stop and a start", 0.0, |backend, _| {
            backend.stop();
            backend.start(&SourceId::WholeSystem).unwrap();
        }),
        ("another default output", 0.0, |backend, fake| {
            picks_default(backend, fake, HEADSET);
        }),
        ("another default output and back", 0.0, |backend, fake| {
            picks_default(backend, fake, HEADSET);
            picks_default(backend, fake, SPEAKERS);
        }),
        ("the master lower", 0.0, |backend, _| {
            backend.set_master_volume(10.0);
        }),
        ("the master higher", 60.0, |backend, _| {
            backend.set_master_volume(60.0);
        }),
        ("the master where it was", 70.0, |backend, _| {
            backend.set_master_volume(70.0);
        }),
        ("the computer's own slider", 40.0, |backend, _| {
            backend.set_output_level(SPEAKERS, 0.4);
            backend.follow_volumes();
        }),
    ];
    let mut wrong = Vec::new();
    for stand_in in [false, true] {
        for untagged in [false, true] {
            for (act, to, run) in acts {
                // Only Linux counts the fold as through at once.
                if !untagged && act.starts_with("another default output") {
                    continue;
                }
                let started = |late: bool| {
                    let mut backend = updated(50.0);
                    backend.read_decibels(untagged);
                    backend.connect_output(HEADSET, "Headset");
                    backend.set_output_level(HEADSET, 0.5);
                    backend.list_outputs().unwrap();
                    let fakes = stand_in.then(|| with_stand_in(&mut backend));
                    if late {
                        backend.delay_volume_writes();
                    }
                    backend.start(&SourceId::WholeSystem).unwrap();
                    backend.follow_volumes();
                    run(&mut backend, fakes.as_ref().map(|(fake, _)| fake));
                    backend
                };
                let mut prompt = started(false);
                all_show(&mut prompt);
                let settles = output_db(&mut prompt, SPEAKERS);
                let chosen = position_db(70.0) + row_db(60.0, position_db(50.0));
                for waits in SHOWS_AFTER {
                    let mut backend = started(true);
                    let loudest = loudest_until_shown(&mut backend, SPEAKERS, waits);
                    let after = output_db(&mut backend, SPEAKERS);
                    let louder = loudest > chosen.max(position_db(to)) + 0.02;
                    // The computer's own slider came before the fold there.
                    let settled = untagged && waits.is_empty() && to != 40.0;
                    if louder || settled && (after - settles).abs() > 0.8 {
                        wrong.push(format!(
                            "{act}, stand-in {stand_in}, untagged {untagged}, shown after \
                             {waits:?}: {chosen:.2} dB, then up to {loudest:.2}, then \
                             {after:.2}, not {settles:.2}"
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// covers: S502
#[test]
fn a_speaker_unplugged_before_its_fold_shows_comes_back_as_loud_and_moves_from_there() {
    let mut prompt = updated(50.0);
    prompt.start(&SourceId::WholeSystem).unwrap();
    let folded = volume(&mut prompt, SPEAKERS).0;
    let mut wrong = Vec::new();
    for stand_in in [false, true] {
        for (default, in_app) in [
            ("again", false),
            ("again", true),
            ("another", false),
            ("no other", false),
        ] {
            // The original plays there then, and no copy (S470).
            if stand_in && default == "again" {
                continue;
            }
            for (back_at, to) in [(0.7, 0.75), (0.7, 0.65), (folded, 0.26), (folded, 0.16)] {
                for soon in [true, false] {
                    let mut backend = updated(50.0);
                    backend.read_decibels(true);
                    backend.connect_output(HEADSET, "Headset");
                    backend.set_output_level(HEADSET, 0.5);
                    backend.list_outputs().unwrap();
                    let fakes = stand_in.then(|| with_stand_in(&mut backend));
                    let fake = fakes.as_ref().map(|(fake, _)| fake);
                    backend.delay_volume_writes();
                    backend.start(&SourceId::WholeSystem).unwrap();
                    stand_in_shows(&mut backend);
                    backend.disconnect_output(SPEAKERS);
                    // What was on its way to it is lost.
                    backend.delay_volume_writes();
                    if default == "no other" {
                        follow_default(&mut backend);
                    } else {
                        picks_default(&mut backend, fake, HEADSET);
                    }
                    backend.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
                    backend.set_output_level(SPEAKERS, back_at);
                    if default == "again" {
                        picks_default(&mut backend, fake, SPEAKERS);
                    } else {
                        backend.poll();
                    }
                    stand_in_shows(&mut backend);
                    if !soon {
                        all_show(&mut backend);
                    }
                    let back = output_db(&mut backend, SPEAKERS);
                    // Beside another default output it keeps the level it had (S529).
                    let wanted = position_db(70.0) + row_db(60.0, position_db(50.0));
                    if in_app {
                        backend.set_master_volume(f64::from(to) * 100.0);
                        all_show(&mut backend);
                    } else {
                        backend.set_output_level(SPEAKERS, to);
                        backend.follow_volumes();
                    }
                    let moved = output_db(&mut backend, SPEAKERS) - back;
                    let by = position_db(f64::from(to) * 100.0)
                        - position_db(f64::from(back_at) * 100.0);
                    if (back - wanted).abs() > 0.8 || (moved - by).abs() > 0.8 {
                        wrong.push(format!(
                            "{default} default, in the app {in_app}, stand-in {stand_in}, back at {back_at}, soon {soon}: \
                             {back:.2} dB, not {wanted:.2}, and by {moved:.2} to {to}, not {by:.2}"
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

impl MockBackend {
    fn fold_on_its_way(&self) -> Option<RowFold> {
        self.folds_on_their_way().into_iter().next()
    }
}

/// The first start after the update, on speakers that lose the fold's write,
/// with the plug where `unplugged`.
fn loses_its_fold(source: &SourceId, unplugged: bool) -> MockBackend {
    let mut backend = updated(50.0);
    backend.read_decibels(true);
    backend.connect_output(HEADSET, "Headset");
    backend.set_output_level(HEADSET, 0.5);
    backend.add_app(4242, "player.exe");
    backend.list_outputs().unwrap();
    backend.delay_volume_writes();
    backend.start(source).unwrap();
    if unplugged {
        backend.disconnect_output(SPEAKERS);
    }
    backend.delay_volume_writes();
    backend
}

fn plugs_in(backend: &mut MockBackend, at: f64) {
    backend.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
    backend.set_output_level(SPEAKERS, at as f32);
}

fn passes(backend: &mut MockBackend, span: Duration) {
    backend.hold_ui_loop(span);
    backend.poll();
    backend.poll();
}

/// What the speakers played at 70 and the desk at master 50, each at row 60.
fn chosen_db() -> (f64, f64) {
    let row = row_db(60.0, position_db(50.0));
    (position_db(70.0) + row, row)
}

// covers: S502
#[test]
fn a_speaker_that_lost_its_fold_is_as_loud_at_the_next_launch() {
    let (chosen, desk) = chosen_db();
    let mut wrong = Vec::new();
    for default in [HEADSET, SPEAKERS] {
        for way in [
            "back before the quit",
            "unplugged at the quit",
            "never gone",
        ] {
            let mut backend = loses_its_fold(&SourceId::WholeSystem, way != "never gone");
            if default == HEADSET {
                picks_default(&mut backend, None, HEADSET);
            }
            passes(&mut backend, Duration::from_secs(6));
            if way == "back before the quit" {
                plugs_in(&mut backend, 0.7);
                backend.set_default_output(default);
                follow_default(&mut backend);
                passes(&mut backend, Duration::from_secs(1));
            }
            let fold = backend.fold_on_its_way();
            let row = fold
                .filter(|fold| fold.output == SPEAKERS)
                .map_or(backend.policy.settings(SPEAKERS).volume, |fold| fold.own.1);
            let stored = backend.stored_master().unwrap();
            if way == "unplugged at the quit" {
                plugs_in(&mut backend, 0.7);
            }
            let mut next = relaunched(&mut backend, default, Some((stored, row)));
            next.read_decibels(true);
            next.list_outputs().unwrap();
            next.start(&SourceId::WholeSystem).unwrap();
            next.poll();
            // Beside another default output it keeps the level it had (S529).
            let (now, others) = (output_db(&mut next, SPEAKERS), gain_db(&next, DESK));
            if (now - chosen).abs() > 0.8 || (others - desk).abs() > 0.8 {
                wrong.push(format!(
                    "{way}, default {default}: {now:.2} dB, not {chosen:.2}, and the desk \
                     {others:.2}, not {desk:.2}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// covers: S502, S506
#[test]
fn the_others_count_from_the_volume_a_speaker_shows_once_it_is_back_without_its_fold() {
    let (chosen, desk) = chosen_db();
    let mut wrong = Vec::new();
    for source in [SourceId::WholeSystem, SourceId::App { root_pid: 4242 }] {
        for away in [1, 6] {
            for soon in [false, true] {
                for to in [0.75, 0.65] {
                    let mut backend = loses_its_fold(&source, true);
                    follow_default(&mut backend);
                    passes(&mut backend, Duration::from_secs(away));
                    plugs_in(&mut backend, 0.7);
                    backend.set_default_output(SPEAKERS);
                    if !soon {
                        backend.poll();
                        passes(&mut backend, Duration::from_secs(1));
                    }
                    backend.set_output_level(SPEAKERS, to as f32);
                    backend.follow_volumes();
                    passes(&mut backend, Duration::from_secs(1));
                    // What it shows in the first half second is no move of the user's.
                    let by = if soon {
                        0.0
                    } else {
                        position_db(to * 100.0) - position_db(70.0)
                    };
                    // On the way up the others reach full with the default output (S500).
                    let others_by = if by > 0.0 {
                        position_db(50.0) * by / position_db(70.0)
                    } else {
                        by
                    };
                    let now = output_db(&mut backend, SPEAKERS);
                    let others = gain_db(&backend, DESK);
                    if (now - chosen - by).abs() > 0.8 || (others - desk - others_by).abs() > 0.8 {
                        wrong.push(format!(
                            "{source:?}, {away} s away, soon {soon}, to {to}: {now:.2} dB from \
                             {chosen:.2}, not by {by:.2}, and the desk {others:.2} from {desk:.2}, \
                             not by {others_by:.2}"
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// covers: S502
#[test]
fn a_speaker_back_at_another_volume_first_is_as_loud_with_or_without_its_fold() {
    let (chosen, desk) = chosen_db();
    let mut prompt = updated(50.0);
    prompt.start(&SourceId::WholeSystem).unwrap();
    let folded = level(&mut prompt, SPEAKERS);
    let mut wrong = Vec::new();
    for another in [true, false] {
        for away in [1, 6] {
            for then in [folded, 0.7] {
                let mut backend = loses_its_fold(&SourceId::WholeSystem, true);
                if another {
                    picks_default(&mut backend, None, HEADSET);
                } else {
                    follow_default(&mut backend);
                }
                passes(&mut backend, Duration::from_secs(away));
                plugs_in(&mut backend, 0.4);
                if !another {
                    backend.set_default_output(SPEAKERS);
                }
                backend.poll();
                passes(&mut backend, Duration::from_millis(100));
                backend.set_output_level(SPEAKERS, then as f32);
                backend.follow_volumes();
                passes(&mut backend, Duration::from_secs(1));
                let now = output_db(&mut backend, SPEAKERS);
                let others = gain_db(&backend, DESK);
                if (now - chosen).abs() > 0.8 || (others - desk).abs() > 0.8 {
                    wrong.push(format!(
                        "another default {another}, {away} s away, at 0.4 and then {then:.2}: \
                         {now:.2} dB, not {chosen:.2}, and the desk {others:.2}, not {desk:.2}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// AudioSync quit and started again on the speakers, which are at 70 then.
fn next_launch(old: &mut MockBackend) -> MockBackend {
    let fold = old.fold_on_its_way();
    let row = fold
        .filter(|fold| fold.output == SPEAKERS)
        .map_or(old.policy.settings(SPEAKERS).volume, |fold| fold.own.1);
    let stored = old.stored_master().unwrap();
    plugs_in(old, 0.7);
    let mut next = relaunched(old, SPEAKERS, Some((stored, row)));
    next.read_decibels(true);
    next.list_outputs().unwrap();
    next.start(&SourceId::WholeSystem).unwrap();
    next.poll();
    next
}

// covers: S502, S506
#[test]
fn a_slider_moved_in_the_app_while_the_speaker_is_unplugged_leaves_every_speaker_as_loud() {
    let (chosen, desk) = chosen_db();
    let mut wrong = Vec::new();
    for source in [SourceId::WholeSystem, SourceId::App { root_pid: 4242 }] {
        for away in [1, 6] {
            for slider in [10.0, 60.0] {
                for quits in [false, true] {
                    let mut backend = loses_its_fold(&source, true);
                    follow_default(&mut backend);
                    backend.set_master_volume(slider);
                    passes(&mut backend, Duration::from_secs(away));
                    let mut by = 0.0;
                    if quits {
                        backend = next_launch(&mut backend);
                    } else {
                        plugs_in(&mut backend, 0.7);
                        backend.set_default_output(SPEAKERS);
                        backend.poll();
                        passes(&mut backend, Duration::from_secs(1));
                        backend.set_output_level(SPEAKERS, 0.65);
                        backend.follow_volumes();
                        by = position_db(65.0) - position_db(70.0);
                    }
                    let now = output_db(&mut backend, SPEAKERS);
                    let others = gain_db(&backend, DESK);
                    if (now - chosen - by).abs() > 0.8 || (others - desk - by).abs() > 0.8 {
                        wrong.push(format!(
                            "{source:?}, {away} s away, the slider at {slider}, quits {quits}: \
                             {now:.2} dB, not {:.2}, and the desk {others:.2}, not {:.2}",
                            chosen + by,
                            desk + by
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The first start after the update, with the fold still on its way.
fn folding(source: &SourceId, stand_in: bool) -> MockBackend {
    let mut backend = updated(50.0);
    backend.read_decibels(true);
    backend.connect_output(HEADSET, "Headset");
    backend.add_app(4242, "player.exe");
    backend.list_outputs().unwrap();
    if stand_in {
        with_stand_in(&mut backend);
    }
    backend.delay_volume_writes();
    backend.start(source).unwrap();
    stand_in_shows(&mut backend);
    backend
}

/// The speakers are unplugged for `away`, and what was on its way to them is
/// lost.
fn unplugs(backend: &mut MockBackend, away: Duration) {
    backend.disconnect_output(SPEAKERS);
    backend.delay_volume_writes();
    follow_default(backend);
    stand_in_shows(backend);
    passes(backend, away);
    stand_in_shows(backend);
}

/// They are back at `at`, as the default output again.
fn comes_back(backend: &mut MockBackend, at: f64, stand_in: bool) {
    plugs_in(backend, at);
    if !stand_in {
        backend.set_default_output(SPEAKERS);
    }
    backend.poll();
    stand_in_shows(backend);
}

// covers: S502, S506
#[test]
fn a_slider_moved_right_before_the_plug_is_pulled_makes_no_speaker_louder() {
    let (chosen, desk) = chosen_db();
    let mut wrong = Vec::new();
    for (source, stand_in) in [
        (SourceId::WholeSystem, false),
        (SourceId::App { root_pid: 4242 }, false),
        (SourceId::WholeSystem, true),
    ] {
        for away in [1, 6] {
            for slider in [10.0, 60.0] {
                for quits in [false, true] {
                    let mut backend = folding(&source, stand_in);
                    backend.set_master_volume(slider);
                    stand_in_shows(&mut backend);
                    unplugs(&mut backend, Duration::from_secs(away));
                    if quits {
                        backend = next_launch(&mut backend);
                    } else {
                        comes_back(&mut backend, 0.7, stand_in);
                        passes(&mut backend, Duration::from_secs(1));
                    }
                    let now = output_db(&mut backend, SPEAKERS);
                    let others = gain_db(&backend, DESK);
                    if (now - chosen).abs() > 0.8 || (others - desk).abs() > 0.8 {
                        wrong.push(format!(
                            "{source:?}, stand-in {stand_in}, the slider at {slider}, {away} s \
                             away, quits {quits}: {now:.2} dB, not {chosen:.2}, and the desk \
                             {others:.2}, not {desk:.2}"
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// covers: S502, S500
#[test]
fn a_slider_move_the_speaker_took_before_the_unplug_counts_for_every_speaker_once_it_is_back() {
    let (_, desk) = chosen_db();
    let mut prompt = updated(50.0);
    prompt.start(&SourceId::WholeSystem).unwrap();
    let folded = position_db(level(&mut prompt, SPEAKERS) * 100.0);
    let mut wrong = Vec::new();
    for away in [1, 6] {
        for slider in [10.0, 60.0] {
            // PipeWire may show full volume first.
            for first in [slider / 100.0, 1.0] {
                let mut backend = folding(&SourceId::WholeSystem, false);
                backend.set_master_volume(slider);
                unplugs(&mut backend, Duration::from_secs(away));
                comes_back(&mut backend, first, false);
                backend.set_output_level(SPEAKERS, (slider / 100.0) as f32);
                backend.follow_volumes();
                passes(&mut backend, Duration::from_secs(1));
                let own = position_db(slider);
                // The others reach full at most (S500).
                let by = (own - folded).min(-position_db(50.0));
                let now = output_db(&mut backend, SPEAKERS);
                let others = gain_db(&backend, DESK);
                if (now - own).abs() > 0.8 || (others - desk - by).abs() > 0.8 {
                    wrong.push(format!(
                        "the slider at {slider}, {away} s away, first at {first}: {now:.2} dB, \
                         not {own:.2}, and the desk {others:.2}, not {:.2}",
                        desk + by
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// covers: S502, S500
#[test]
fn a_slider_move_before_the_unplug_and_a_stop_while_away_raise_no_speaker() {
    let (chosen, desk) = chosen_db();
    let mut prompt = updated(50.0);
    prompt.start(&SourceId::WholeSystem).unwrap();
    let folded = position_db(level(&mut prompt, SPEAKERS) * 100.0);
    let mut wrong = Vec::new();
    for slider in [10.0, 60.0] {
        let took = slider / 100.0;
        for (first, then) in [
            (1.0, 1.0),
            (0.4, 0.4),
            (1.0, 0.7),
            (1.0, took),
            (took, took),
        ] {
            let mut backend = folding(&SourceId::WholeSystem, false);
            backend.set_master_volume(slider);
            unplugs(&mut backend, Duration::from_millis(600));
            backend.stop();
            passes(&mut backend, Duration::from_secs(1));
            comes_back(&mut backend, first, false);
            passes(&mut backend, Duration::from_millis(100));
            backend.set_output_level(SPEAKERS, then as f32);
            backend.follow_volumes();
            passes(&mut backend, Duration::from_secs(1));
            backend.start(&SourceId::WholeSystem).unwrap();
            passes(&mut backend, Duration::from_secs(1));
            let (own, by) = if then == took {
                let own = position_db(slider);
                (own, (own - folded).min(-position_db(50.0)))
            } else {
                (chosen, 0.0)
            };
            let now = output_db(&mut backend, SPEAKERS);
            let others = gain_db(&backend, DESK);
            if (now - own).abs() > 0.8 || (others - desk - by).abs() > 0.8 {
                wrong.push(format!(
                    "the slider at {slider}, back at {first} and then {then}: {now:.2} dB, not \
                     {own:.2}, and the desk {others:.2}, not {:.2}",
                    desk + by
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The speakers right as they are back without their fold: behind a stand-in,
/// or with another default output since.
fn back_without_its_fold(stand_in: bool) -> MockBackend {
    let mut backend = folding(&SourceId::WholeSystem, stand_in);
    if stand_in {
        unplugs(&mut backend, Duration::from_secs(1));
    } else {
        backend.disconnect_output(SPEAKERS);
        backend.delay_volume_writes();
        picks_default(&mut backend, None, HEADSET);
        passes(&mut backend, Duration::from_secs(1));
    }
    plugs_in(&mut backend, 0.7);
    backend
}

/// AudioSync sees them at once and again a second later.
fn is_back_for_a_second(backend: &mut MockBackend) {
    for span in [Duration::ZERO, Duration::from_secs(1)] {
        passes(backend, span);
        stand_in_shows(backend);
    }
}

// covers: S502
#[test]
fn a_speaker_whose_volume_is_restored_only_later_is_no_louder_without_its_fold() {
    let (chosen, _) = chosen_db();
    let mut wrong = Vec::new();
    for stand_in in [true, false] {
        for first in [0.4, 1.0] {
            let mut backend = back_without_its_fold(stand_in);
            backend.set_output_level(SPEAKERS, first);
            is_back_for_a_second(&mut backend);
            backend.set_output_level(SPEAKERS, 0.7);
            backend.follow_volumes();
            passes(&mut backend, Duration::from_secs(1));
            let now = output_db(&mut backend, SPEAKERS);
            if now - chosen > 0.8 {
                wrong.push(format!(
                    "stand-in {stand_in}, at {first} and later 0.7: {now:.2} dB, not {chosen:.2}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// covers: S502, S505
#[test]
fn a_speaker_back_without_a_readable_volume_has_the_lost_fold_in_its_row() {
    let row = row_db(60.0, position_db(50.0));
    for stand_in in [true, false] {
        let mut backend = back_without_its_fold(stand_in);
        backend.hide_output_volume(SPEAKERS);
        is_back_for_a_second(&mut backend);
        let own = row_db(backend.policy.settings(SPEAKERS).volume, 0.0);
        assert!(
            (own - row).abs() < 0.8,
            "stand-in {stand_in}: its row {own:.2} dB, not {row:.2}"
        );
        let now = gain_db(&backend, SPEAKERS);
        // Beside another default output they keep the level they had (S529).
        let wanted = row + if stand_in { position_db(50.0) } else { 0.0 };
        assert!(
            (now - wanted).abs() < 0.8,
            "stand-in {stand_in}: {now:.2} dB, not {wanted:.2}"
        );
    }
}

// covers: S502, S506
#[test]
fn a_speaker_back_at_a_third_volume_makes_no_speaker_louder() {
    let (chosen, desk) = chosen_db();
    let mut prompt = updated(50.0);
    prompt.start(&SourceId::WholeSystem).unwrap();
    let folded = level(&mut prompt, SPEAKERS);
    let mut wrong = Vec::new();
    for stand_in in [true, false] {
        for away in [1, 6] {
            for third in [0.4, 1.0] {
                for then in [folded, 0.7, third] {
                    let mut backend = folding(&SourceId::WholeSystem, stand_in);
                    unplugs(&mut backend, Duration::from_secs(away));
                    comes_back(&mut backend, third, stand_in);
                    let first = output_db(&mut backend, SPEAKERS);
                    passes(&mut backend, Duration::from_millis(100));
                    backend.set_output_level(SPEAKERS, then as f32);
                    backend.follow_volumes();
                    stand_in_shows(&mut backend);
                    passes(&mut backend, Duration::from_secs(1));
                    stand_in_shows(&mut backend);
                    let now = output_db(&mut backend, SPEAKERS);
                    let others = gain_db(&backend, DESK);
                    // Its row counts from the level found, so it may rest below.
                    let rests = if stand_in && then == 0.4 {
                        position_db(40.0) - position_db(70.0)
                    } else {
                        0.0
                    };
                    if first - chosen > 0.8
                        || (now - chosen - rests).abs() > 0.8
                        || (others - desk).abs() > 0.8
                    {
                        wrong.push(format!(
                            "stand-in {stand_in}, {away} s away, at {third} and then {then:.2}: \
                             {first:.2} dB and then {now:.2}, not {chosen:.2}, and the desk \
                             {others:.2}, not {desk:.2}"
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// covers: S502, S506
#[test]
fn a_speaker_back_as_the_default_at_another_volume_first_makes_no_speaker_louder() {
    let (chosen, desk) = chosen_db();
    let mut wrong = Vec::new();
    for away in [1, 6] {
        for first in [0.4, 1.0] {
            let mut backend = folding(&SourceId::WholeSystem, false);
            backend.disconnect_output(SPEAKERS);
            backend.delay_volume_writes();
            picks_default(&mut backend, None, HEADSET);
            passes(&mut backend, Duration::from_secs(away));
            plugs_in(&mut backend, first);
            picks_default(&mut backend, None, SPEAKERS);
            passes(&mut backend, Duration::from_millis(100));
            backend.set_output_level(SPEAKERS, 0.7);
            backend.follow_volumes();
            passes(&mut backend, Duration::from_secs(1));
            let now = output_db(&mut backend, SPEAKERS);
            let others = gain_db(&backend, DESK);
            if (now - chosen).abs() > 0.8 || (others - desk).abs() > 0.8 {
                wrong.push(format!(
                    "{away} s away, at {first} and then 0.7: {now:.2} dB, not {chosen:.2}, and \
                     the desk {others:.2}, not {desk:.2}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// covers: S502, S506
#[test]
fn a_slider_moved_down_around_the_return_of_a_speaker_stays_down_for_every_speaker() {
    let (chosen, desk) = chosen_db();
    let mut wrong = Vec::new();
    for away in [1, 6] {
        // The slider stands at 50 while the speaker is away, and then at its volume.
        for (while_away, at, to) in [(true, 0.7, 35.0), (false, 1.0, 50.0)] {
            let mut backend = folding(&SourceId::WholeSystem, true);
            unplugs(&mut backend, Duration::from_secs(away));
            if while_away {
                backend.set_master_volume(to);
                stand_in_shows(&mut backend);
            }
            comes_back(&mut backend, at, true);
            passes(&mut backend, Duration::from_millis(100));
            if !while_away {
                backend.set_master_volume(to);
                all_show(&mut backend);
            }
            passes(&mut backend, Duration::from_secs(1));
            let (own, by) = if while_away {
                (0.0, position_db(to) - position_db(50.0))
            } else {
                (position_db(to), position_db(to))
            };
            let now = output_db(&mut backend, SPEAKERS);
            let others = gain_db(&backend, DESK);
            if (now - chosen - own).abs() > 0.8 || (others - desk - by).abs() > 0.8 {
                wrong.push(format!(
                    "{away} s away, the slider to {to}, while away {while_away}: {now:.2} dB, \
                     not {:.2}, and the desk {others:.2}, not {:.2}",
                    chosen + own,
                    desk + by
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// covers: S502
#[test]
fn with_a_stand_in_a_fold_lost_with_the_plug_leaves_the_next_launch_as_loud() {
    let (chosen, desk) = chosen_db();
    let mut wrong = Vec::new();
    for away in [100, 1000] {
        for back in [None, Some(0), Some(1000)] {
            let mut backend = updated(50.0);
            backend.read_decibels(true);
            backend.connect_output(HEADSET, "Headset");
            backend.list_outputs().unwrap();
            let _fakes = with_stand_in(&mut backend);
            backend.delay_volume_writes();
            backend.start(&SourceId::WholeSystem).unwrap();
            stand_in_shows(&mut backend);
            backend.disconnect_output(SPEAKERS);
            // What was on its way to it is lost.
            backend.delay_volume_writes();
            follow_default(&mut backend);
            stand_in_shows(&mut backend);
            passes(&mut backend, Duration::from_millis(away));
            stand_in_shows(&mut backend);
            if let Some(back) = back {
                plugs_in(&mut backend, 0.7);
                backend.poll();
                stand_in_shows(&mut backend);
                passes(&mut backend, Duration::from_millis(back));
                stand_in_shows(&mut backend);
            }
            let mut next = next_launch(&mut backend);
            let (now, others) = (output_db(&mut next, SPEAKERS), gain_db(&next, DESK));
            if (now - chosen).abs() > 0.8 || (others - desk).abs() > 0.8 {
                wrong.push(format!(
                    "{away} ms away, back {back:?} ms before the quit: {now:.2} dB, not \
                     {chosen:.2}, and the desk {others:.2}, not {desk:.2}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// covers: S505, S507
#[test]
fn the_notice_names_the_master_the_user_had_on_an_output_without_a_volume() {
    for late in [false, true] {
        let mut backend = updated(50.0);
        backend.connect_output(HEADSET, "Headset");
        backend.hide_output_volume(HEADSET);
        backend.set_default_output(HEADSET);
        backend.list_outputs().unwrap();
        if late {
            backend.delay_volume_writes();
        }
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        near(backend.master_volume(), 50.0);
        assert_eq!(backend.master_view().notice, None, "late {late}");
        backend.set_default_output(SPEAKERS);
        follow_default(&mut backend);
        if late {
            all_show(&mut backend);
        }
        let notice = backend.master_view().notice;
        let Some(MasterNotice::LowerNumber { before, now }) = notice else {
            panic!("late {late}: {notice:?}");
        };
        near(now, backend.master_volume());
        near(before, 50.0);
    }
}

// covers: S502, S500
#[test]
fn a_master_moved_before_the_fold_shows_moves_every_speaker_by_as_much() {
    for stand_in in [false, true] {
        for to in [60.0, 50.0, 35.0] {
            let mut backend = updated(50.0);
            let _fakes = stand_in.then(|| with_stand_in(&mut backend));
            backend.delay_volume_writes();
            backend.start(&SourceId::WholeSystem).unwrap();
            let (own, others) = (speakers_db(&mut backend), gain_db(&backend, DESK));
            near(backend.master_volume(), 70.0);
            let moved = position_db(to) - position_db(70.0);
            if stand_in {
                backend.apply_late_writes_to(CABLE);
                backend.set_output_level(CABLE, (to / 100.0) as f32);
                backend.follow_volumes();
            } else {
                backend.set_master_volume(to);
            }
            near(gain_db(&backend, DESK), others);
            all_show(&mut backend);
            let case = format!("stand-in {stand_in}, to {to}");
            assert!((backend.master_volume() - to).abs() < 0.6, "{case}");
            let now = gain_db(&backend, DESK) - others;
            assert!((now - moved).abs() < 0.8, "{case}: the others by {now}");
            let now = speakers_db(&mut backend) - own;
            assert!((now - moved).abs() < 0.8, "{case}: the speakers by {now}");
        }
    }
}

// covers: S502, S500
#[test]
fn a_master_moved_right_before_the_first_start_leaves_no_number_to_move_on_from() {
    for stand_in in [false, true] {
        for (untagged, late) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut backend = updated(50.0);
            backend.read_decibels(untagged);
            let _fakes = stand_in.then(|| with_stand_in(&mut backend));
            backend.set_master_volume(75.0);
            backend.follow_volumes();
            if late {
                backend.delay_volume_writes();
            }
            backend.start(&SourceId::WholeSystem).unwrap();
            let (shown, others) = (backend.master_volume(), gain_db(&backend, DESK));
            backend.set_master_volume(shown * 0.9);
            all_show(&mut backend);
            let case = format!("stand-in {stand_in}, untagged {untagged}, late {late}");
            let now = gain_db(&backend, DESK) - others;
            let moved = position_db(90.0);
            assert!(
                (now - moved).abs() < 0.8,
                "{case}: from {shown}, by {now} dB"
            );
            let to = backend.master_volume();
            assert!((to - shown * 0.9).abs() < 0.6, "{case}: at {to}");
        }
    }
}

// covers: S502
#[test]
fn a_master_move_that_shows_only_after_the_first_start_moves_no_other_speaker() {
    for stand_in in [false, true] {
        for untagged in [false, true] {
            let mut backend = updated(50.0);
            backend.read_decibels(untagged);
            let _fakes = stand_in.then(|| with_stand_in(&mut backend));
            backend.delay_volume_writes();
            backend.set_master_volume(90.0);
            backend.follow_volumes();
            backend.start(&SourceId::WholeSystem).unwrap();
            let others = row_db(60.0, position_db(50.0));
            near(gain_db(&backend, DESK), others);
            while backend.apply_late_write() {
                backend.follow_volumes();
                near(gain_db(&backend, DESK), others);
            }
            assert!(level(&mut backend, SPEAKERS) < 0.3);
        }
    }
}

// covers: S502
#[test]
fn a_master_turned_down_right_before_the_first_start_is_no_louder_after_it() {
    for stand_in in [false, true] {
        for untagged in [false, true] {
            for to in [10.0, 0.0] {
                let mut backend = updated(50.0);
                backend.read_decibels(untagged);
                let _fakes = stand_in.then(|| with_stand_in(&mut backend));
                backend.delay_volume_writes();
                backend.set_master_volume(to);
                backend.start(&SourceId::WholeSystem).unwrap();
                let others = gain_db(&backend, DESK);
                all_show(&mut backend);
                let case = format!("stand-in {stand_in}, untagged {untagged}, to {to}");
                let now = level(&mut backend, SPEAKERS) * 100.0;
                assert!(now < to + 0.6, "{case}: the speakers at {now}");
                let shown = backend.master_volume();
                assert!((shown - now).abs() < 0.6, "{case}: the slider at {shown}");
                let after = gain_db(&backend, DESK);
                assert!(
                    after <= others + 0.02,
                    "{case}: the desk from {others} to {after}"
                );
            }
        }
    }
}

// covers: S499, S502
#[test]
fn a_kill_before_a_level_turned_down_shows_leaves_nothing_louder_at_the_next_start() {
    for steepness in [1.0, 0.55] {
        for to in [40.0, 10.0, 0.0] {
            let case = format!("steepness {steepness}, to {to}");
            let mut backend = updated(50.0);
            backend.bend_volume_curve(steepness);
            backend.connect_output(HEADSET, "Headset");
            let disk = save_folds_on(&mut backend);
            backend.delay_volume_writes();
            backend.set_master_volume(to);
            backend.start(&SourceId::WholeSystem).unwrap();
            let others = gain_db(&backend, DESK);
            let at_once = disk.lock().unwrap().take();
            let mut all_saved = relaunched(&mut backend, SPEAKERS, None);
            let mut nothing_saved = updated(50.0);
            nothing_saved.connect_output(HEADSET, "Headset");
            nothing_saved.set_output_level(SPEAKERS, (to / 100.0) as f32);
            let saved_at_once =
                at_once.map(|saved| relaunched(&mut backend, SPEAKERS, Some(saved)));
            let nexts = [&mut all_saved, &mut nothing_saved];
            for (which, next) in nexts.into_iter().chain(&mut { saved_at_once }).enumerate() {
                next.bend_volume_curve(steepness);
                next.list_outputs().unwrap();
                next.start(&SourceId::WholeSystem).unwrap();
                next.poll();
                let now = level(next, SPEAKERS) * 100.0;
                assert!(
                    now < to + 0.6,
                    "{case}, file {which}: the speakers at {now}"
                );
                let desk = gain_db(next, DESK);
                assert!(
                    desk < others + 0.3 || desk == others,
                    "{case}, file {which}: the desk from {others} to {desk}"
                );
                // Whichever file it was, the output is folded once.
                let mut again = relaunched(next, SPEAKERS, None);
                again.bend_volume_curve(steepness);
                again.list_outputs().unwrap();
                again.start(&SourceId::WholeSystem).unwrap();
                again.poll();
                near(level(&mut again, SPEAKERS) * 100.0, now);
            }
        }
    }
}

/// The speakers are turned down right before the first start and left for the headphones, at once or
/// once all shows. Windows hasn't said yet what dB the level they were left at has.
// covers: S529, S502, S499
#[test]
fn speakers_turned_down_right_before_the_first_start_and_left_at_once_play_as_those_left_later() {
    let mut wrong = Vec::new();
    let cards = [(0.5, 0.7), (1.0, 0.7), (1.5, 0.7), (0.5, 1.0), (1.5, 1.0)];
    for (untagged, (bend, found)) in cards
        .map(|card| (false, card))
        .into_iter()
        .chain([(true, (1.0, 0.7))])
    {
        for to in [10.0, 5.0] {
            let plays = |at_once: bool| {
                let mut backend = updated(50.0);
                backend.read_decibels(untagged);
                backend.bend_volume_curve(bend);
                backend.set_output_level(SPEAKERS, found);
                backend.connect_output(HEADSET, "Headset");
                backend.set_output_level(HEADSET, 0.5);
                backend.list_outputs().unwrap();
                backend.follow_volumes();
                backend.delay_volume_writes();
                backend.set_master_volume(to);
                backend.start(&SourceId::WholeSystem).unwrap();
                if !at_once {
                    lets_time_pass(&mut backend);
                }
                backend.set_default_output(HEADSET);
                follow_default(&mut backend);
                let heard = |backend: &mut MockBackend| {
                    let own = level(backend, SPEAKERS);
                    let db = bend * position_db(own * 100.0);
                    (own, db + gain_db(backend, SPEAKERS))
                };
                let mut plays = vec![heard(&mut backend)];
                let master = backend.master_volume();
                for to in [0.8, 1.0] {
                    lets_time_pass(&mut backend);
                    backend.set_master_volume(master * to);
                    lets_time_pass(&mut backend);
                    plays.push(heard(&mut backend));
                }
                plays
            };
            let (now, later) = (plays(true), plays(false));
            // Found at its top, nothing told how its curve lies as its row was set, a known limit.
            let told = found < 1.0;
            // Where the fold was quieter and stands, the card rounds both it and the way down from it.
            let stands = later[0].0 + 0.02 < to / 100.0;
            let step = if stands { 2.0 } else { 1.0 } * FOLD_STEP_DB;
            let same = now.iter().zip(&later).skip(1).all(|(now, later)| {
                let near = (now.1 - later.1).abs() < step;
                (now.0 - later.0).abs() < f64::from(ROUNDED) && (near || !told)
            });
            let at_first = now[0].1 <= later[0].1 + FOLD_STEP_DB || !told;
            if !(same && at_first && now[2].0 <= to / 100.0 + f64::from(ROUNDED)) {
                wrong.push(format!(
                    "{untagged}, {bend}, {found} to {to}: {now:?}, not {later:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// covers: S502
#[test]
fn a_move_before_a_0_set_right_before_the_first_start_shows_counts_from_the_level_found() {
    for stand_in in [false, true] {
        let mut backend = updated(31.0);
        let _fakes = stand_in.then(|| with_stand_in(&mut backend));
        backend.delay_volume_writes();
        backend.set_master_volume(0.0);
        backend.start(&SourceId::WholeSystem).unwrap();
        near(backend.master_volume(), 70.0);
        let others = gain_db(&backend, DESK);
        backend.set_master_volume(64.0);
        near(gain_db(&backend, DESK), others);
        all_show(&mut backend);
        near(level(&mut backend, SPEAKERS), 0.64);
        let moved = position_db(64.0) - position_db(70.0);
        near(gain_db(&backend, DESK), others + moved);
    }
}

// covers: S502
#[test]
fn a_move_before_the_fold_of_an_old_master_of_0_shows_counts_it_as_through() {
    for stand_in in [false, true] {
        let mut backend = updated(0.0);
        let _fakes = stand_in.then(|| with_stand_in(&mut backend));
        backend.delay_volume_writes();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(gain_of(&backend, DESK), Some(0.0));
        backend.set_master_volume(64.0);
        assert_eq!(gain_of(&backend, DESK), Some(0.0));
        all_show(&mut backend);
        near(level(&mut backend, SPEAKERS), 0.64);
        let own = position_db(60.0) + position_db(64.0);
        near(gain_db(&backend, DESK), own);
    }
}

// covers: S502
#[test]
fn a_level_set_right_before_the_first_start_shows_also_where_the_device_rounds_it_up() {
    for stand_in in [false, true] {
        for untagged in [false, true] {
            let case = format!("stand-in {stand_in}, untagged {untagged}");
            let mut backend = updated(50.0);
            backend.read_decibels(untagged);
            backend.round_volume_writes(SPEAKERS, STEP_DB);
            let _fakes = stand_in.then(|| with_stand_in(&mut backend));
            backend.delay_volume_writes();
            backend.set_master_volume(6.0);
            backend.start(&SourceId::WholeSystem).unwrap();
            let shows = |backend: &mut MockBackend| {
                while backend.apply_late_write() {
                    backend.follow_volumes();
                }
            };
            shows(&mut backend);
            let now = level(&mut backend, SPEAKERS);
            assert!(now > 0.0601 && now < 0.0602, "{case}: {now}");
            let shown = backend.master_volume();
            assert!((shown - 6.0).abs() < 0.1, "{case}: the slider at {shown}");
            if !stand_in {
                continue;
            }
            backend.refuse_volume_writes_to(SPEAKERS, true);
            backend.set_master_volume(41.0);
            backend.mute_master(true);
            backend.refuse_volume_writes_to(SPEAKERS, false);
            follow_default(&mut backend);
            shows(&mut backend);
            let (now, muted) = volume(&mut backend, SPEAKERS);
            assert!(muted && (now - 0.41).abs() < ROUNDED, "{case}: {now}");
            backend.mute_master(false);
            shows(&mut backend);
            let (now, muted) = volume(&mut backend, SPEAKERS);
            let slider = backend.master_volume() / 100.0;
            assert!(!muted, "{case}: muted");
            near(slider, f64::from(now));
            near(level(&mut backend, CABLE), slider);
        }
    }
}

// covers: S502
#[test]
fn an_unmute_right_before_the_first_start_that_shows_a_second_later_is_heard() {
    for stand_in in [false, true] {
        for untagged in [false, true] {
            for to in [10.0, 0.0] {
                let plays = |late: bool| {
                    let mut backend = updated(50.0);
                    backend.read_decibels(untagged);
                    backend.mute_output(SPEAKERS, true);
                    let _fakes = stand_in.then(|| with_stand_in(&mut backend));
                    backend.list_outputs().unwrap();
                    backend.delay_volume_writes();
                    backend.set_master_volume(to);
                    backend.start(&SourceId::WholeSystem).unwrap();
                    if late {
                        passes(&mut backend, LATE_WRITE * 2);
                    }
                    all_show(&mut backend);
                    let shown = if stand_in { CABLE } else { SPEAKERS };
                    let silence = backend.master_view().silence;
                    let others = gain_of(&backend, DESK).unwrap();
                    (volume(&mut backend, shown), silence, others)
                };
                let (now, soon) = (plays(true), plays(false));
                assert_eq!(
                    now, soon,
                    "stand-in {stand_in}, untagged {untagged}, to {to}"
                );
            }
        }
    }
}

// covers: S502
#[test]
fn an_unmute_right_before_the_first_start_leaves_no_speaker_silent_once_the_volume_is_up() {
    let mut silent = Vec::new();
    for stand_in in [false, true] {
        for untagged in [false, true] {
            for to in [10.0, 0.0] {
                let mut backend = updated(50.0);
                backend.read_decibels(untagged);
                backend.mute_output(SPEAKERS, true);
                let _fakes = stand_in.then(|| with_stand_in(&mut backend));
                backend.list_outputs().unwrap();
                backend.delay_volume_writes();
                backend.set_master_volume(to);
                backend.start(&SourceId::WholeSystem).unwrap();
                passes(&mut backend, LATE_WRITE * 2);
                all_show(&mut backend);
                let slider = if stand_in { CABLE } else { SPEAKERS };
                backend.set_output_level(slider, 0.4);
                backend.follow_volumes();
                all_show(&mut backend);
                let raised = volume(&mut backend, SPEAKERS);
                let others = gain_of(&backend, DESK).unwrap();
                backend.mute_master(false);
                all_show(&mut backend);
                let after = gain_of(&backend, DESK).unwrap();
                let same = others > 0.0 && (others - after).abs() < 1e-6;
                if raised != (0.4, false) || !same {
                    silent.push(format!(
                        "stand-in {stand_in}, untagged {untagged}, to {to}: the speaker at {raised:?}, the others at {others}, after an unmute at {after}"
                    ));
                }
            }
        }
    }
    assert!(silent.is_empty(), "{silent:#?}");
}

// covers: S502
#[test]
fn a_master_move_from_before_the_first_start_that_shows_half_a_second_later_still_counts_for_nothing()
 {
    for stand_in in [false, true] {
        for (untagged, wait) in [(true, 210), (true, 600), (false, 210), (false, 600)] {
            for to in [90.0, 10.0] {
                let mut backend = updated(50.0);
                backend.read_decibels(untagged);
                let _fakes = stand_in.then(|| with_stand_in(&mut backend));
                backend.delay_volume_writes();
                backend.set_master_volume(to);
                backend.follow_volumes();
                backend.hold_ui_loop(Duration::from_millis(300));
                backend.follow_volumes();
                backend.start(&SourceId::WholeSystem).unwrap();
                backend.apply_late_writes_to(CABLE);
                backend.follow_volumes();
                let others = row_db(60.0, position_db(50.0));
                near(gain_db(&backend, DESK), others);
                while backend.apply_late_write() {
                    backend.follow_volumes();
                    backend.hold_ui_loop(Duration::from_millis(wait));
                    backend.follow_volumes();
                    let case = format!("stand-in {stand_in}, untagged {untagged}, {to}, {wait} ms");
                    let now = gain_db(&backend, DESK);
                    assert!((now - others).abs() < 0.02, "{case}: {now}, not {others}");
                    let shown = backend.master_volume();
                    assert!(shown < 70.1, "{case}: the slider at {shown}");
                }
                assert!(level(&mut backend, SPEAKERS) < 0.3);
                near(
                    backend.master_volume(),
                    level(&mut backend, SPEAKERS) * 100.0,
                );
            }
        }
    }
}

// covers: S502
#[test]
fn a_master_move_from_before_the_first_start_that_shows_after_the_next_one_raises_no_other_speaker()
{
    for stand_in in [false, true] {
        for untagged in [false, true] {
            for part in [0.4, 0.9, 1.1] {
                let mut backend = updated(50.0);
                backend.read_decibels(untagged);
                let _fakes = stand_in.then(|| with_stand_in(&mut backend));
                backend.delay_volume_writes();
                backend.set_master_volume(90.0);
                backend.follow_volumes();
                backend.start(&SourceId::WholeSystem).unwrap();
                backend.apply_late_writes_to(CABLE);
                backend.follow_volumes();
                let (shown, others) = (backend.master_volume(), gain_db(&backend, DESK));
                backend.set_master_volume(shown * part);
                backend.apply_late_writes_to(CABLE);
                let (from, to) = (position_db(shown), position_db(shown * part));
                let moved = if part > 1.0 && shown > 69.0 {
                    // Above a level the output still had, the others reach 0 dB with it (S500).
                    position_db(50.0) * (to / from - 1.0)
                } else {
                    to - from
                };
                let case =
                    format!("stand-in {stand_in}, untagged {untagged}, from {shown}, x{part}");
                while backend.apply_late_write() {
                    backend.follow_volumes();
                    let now = gain_db(&backend, DESK) - others;
                    assert!(now < moved.max(0.0) + 0.8, "{case}: louder by {now} dB");
                }
                all_show(&mut backend);
                let now = gain_db(&backend, DESK) - others;
                assert!((now - moved).abs() < 0.8, "{case}: by {now} dB");
                let to = backend.master_volume();
                assert!((to - shown * part).abs() < 0.6, "{case}: at {to}");
            }
        }
    }
}

// covers: S502
#[test]
fn an_output_that_keeps_a_level_from_before_the_first_start_takes_the_slider_there_after_5_s() {
    for stand_in in [false, true] {
        for untagged in [false, true] {
            for part in [0.8, 0.0] {
                let mut backend = updated(50.0);
                backend.read_decibels(untagged);
                let _fakes = stand_in.then(|| with_stand_in(&mut backend));
                backend.delay_volume_writes();
                backend.set_master_volume(90.0);
                backend.follow_volumes();
                backend.start(&SourceId::WholeSystem).unwrap();
                backend.apply_late_writes_to(CABLE);
                let asked = backend.master_volume() * part;
                backend.set_master_volume(asked);
                backend.apply_late_writes_to(CABLE);
                backend.apply_late_write();
                backend.follow_volumes();
                // The output drops the fold and the move after it.
                backend.delay_volume_writes();
                backend.follow_volumes();
                let (others, epoch) = (
                    gain_of(&backend, DESK).unwrap(),
                    backend.master_view().epoch,
                );
                let case = format!("stand-in {stand_in}, untagged {untagged}, x{part}");
                for ms in (300..=5400).step_by(300) {
                    backend.hold_ui_loop(Duration::from_millis(300));
                    backend.follow_volumes();
                    let shown = backend.master_volume();
                    if ms <= 4500 {
                        assert!((shown - asked).abs() < 0.6, "{case}: {shown} after {ms} ms");
                    }
                    let now = gain_of(&backend, DESK).unwrap();
                    assert!((now - others).abs() < 1e-4, "{case}: {now} after {ms} ms");
                }
                near(backend.master_volume(), 90.0);
                assert!(backend.master_view().epoch != epoch, "{case}");
            }
        }
    }
}

// covers: S496, S502
#[test]
fn a_volume_key_right_after_a_fold_that_shows_late_moves_every_speaker() {
    let mut backend = updated(50.0);
    backend.set_output_level(SPEAKERS, 0.15);
    backend.delay_volume_writes();
    backend.start(&SourceId::WholeSystem).unwrap();
    let others = gain_db(&backend, DESK);
    backend.set_output_level(SPEAKERS, 0.135);
    backend.follow_volumes();
    let now = gain_db(&backend, DESK) - others;
    near(now, position_db(13.5) - position_db(15.0));
    near(backend.master_volume(), 13.5);
}

// covers: S502
#[test]
fn only_audiosync_itself_makes_a_slider_the_user_holds_count_for_nothing() {
    for stand_in in [false, true] {
        for (untagged, late) in [(false, false), (false, true), (true, false), (true, true)] {
            let case = format!("stand-in {stand_in}, untagged {untagged}, late {late}");
            let mut backend = updated(50.0);
            backend.connect_output(HEADSET, "Headset");
            backend.set_output_level(HEADSET, 0.5);
            backend.list_outputs().unwrap();
            backend.read_decibels(untagged);
            let fakes = stand_in.then(|| with_stand_in(&mut backend));
            if late {
                backend.delay_volume_writes();
            }
            let taken = |backend: &MockBackend| backend.master_view().epoch;
            follow_default(&mut backend);
            let held = taken(&backend);
            backend.start(&SourceId::WholeSystem).unwrap();
            // Windows shows the lower number only once the output does.
            let shows = !late || untagged;
            assert_eq!(taken(&backend) != held, shows, "{case}: the start");
            all_show(&mut backend);
            assert_ne!(taken(&backend), held, "{case}: the fold");
            let held = taken(&backend);
            backend.set_master_volume(40.0);
            all_show(&mut backend);
            backend.set_output_level(if stand_in { CABLE } else { SPEAKERS }, 0.3);
            backend.follow_volumes();
            all_show(&mut backend);
            backend.mute_master(true);
            all_show(&mut backend);
            backend.mute_master(false);
            all_show(&mut backend);
            backend.stop();
            backend.poll();
            all_show(&mut backend);
            backend.start(&SourceId::WholeSystem).unwrap();
            all_show(&mut backend);
            assert_eq!(taken(&backend), held, "{case}: the user's moves");
            backend.set_default_output(HEADSET);
            if let Some((fake, _)) = &fakes {
                fake.0.borrow_mut().console = Some(HEADSET.to_owned());
                fake.0.borrow_mut().multimedia = Some(HEADSET.to_owned());
            }
            follow_default(&mut backend);
            all_show(&mut backend);
            assert_ne!(taken(&backend), held, "{case}: another default output");
        }
    }
}

// covers: S496, S506
#[test]
fn our_own_late_write_ends_no_wait_of_the_others() {
    let mut backend = backend(true);
    let mut stored = StoredMaster {
        output: Some(HEADSET.to_owned()),
        system_volume: true,
        silent: true,
        ..StoredMaster::default()
    };
    stored.gain_db = Some(-10.0);
    backend.set_stored_master(Some(stored));
    backend.delay_volume_writes();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    assert_eq!(backend.master_view().silence, MasterSilence::Held);
    while backend.apply_late_write() {
        backend.follow_volumes();
        assert_eq!(backend.master_view().silence, MasterSilence::Held);
        assert_eq!(gain_of(&backend, DESK), Some(0.0));
    }
}

/// Plugs `factor` into the speakers' jack: the same output with another form
/// factor.
fn plug(backend: &mut MockBackend, factor: u32) {
    backend.set_output_traits(
        SPEAKERS,
        DeviceTraits {
            form_factor: Some(factor),
            ..DeviceTraits::default()
        },
    );
}

// covers: S506
#[test]
fn another_jack_on_the_same_output_moves_no_other_speaker() {
    for stand_in in [false, true] {
        for volume_first in [false, true] {
            let mut backend = backend(false);
            plug(&mut backend, form_factor::SPEAKERS);
            let _fakes = stand_in.then(|| with_stand_in(&mut backend));
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            backend.set_master_volume(50.0);
            backend.follow_volumes();
            let heard = gain_db(&backend, DESK);
            if volume_first {
                backend.set_output_level(SPEAKERS, 0.9);
                backend.follow_volumes();
                plug(&mut backend, form_factor::HEADPHONES);
            } else {
                plug(&mut backend, form_factor::HEADPHONES);
                backend.follow_volumes();
                backend.set_output_level(SPEAKERS, 0.9);
            }
            backend.follow_volumes();
            near(gain_db(&backend, DESK), heard);
            near(level(&mut backend, SPEAKERS), 0.9);
            near(backend.master_volume(), 90.0);
            // The next move is the user's.
            backend.set_master_volume(40.0);
            assert!(gain_db(&backend, DESK) < heard - 10.0);
            backend.follow_volumes();
            near(level(&mut backend, SPEAKERS), 0.4);
        }
    }
}

// covers: S506
#[test]
fn another_jack_between_sessions_keeps_the_others_at_their_last_gain() {
    let mut backend = backend(false);
    plug(&mut backend, form_factor::HEADPHONES);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.set_master_volume(50.0);
    let heard = gain_db(&backend, DESK);
    backend.stop();
    plug(&mut backend, form_factor::SPEAKERS);
    backend.set_output_level(SPEAKERS, 0.9);
    backend.poll();
    backend.start(&SourceId::WholeSystem).unwrap();
    near(gain_db(&backend, DESK), heard);
}

// covers: S502
#[test]
fn another_jack_between_sessions_lets_go_of_a_slider_the_user_holds() {
    for (stand_in, untagged) in [(false, false), (false, true), (true, false), (true, true)] {
        for volume_first in [false, true] {
            let case = format!("stand-in {stand_in}, untagged {untagged}, {volume_first}");
            let mut backend = backend(untagged);
            plug(&mut backend, form_factor::HEADPHONES);
            let _fakes = stand_in.then(|| with_stand_in(&mut backend));
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            backend.stop();
            backend.poll();
            let held = backend.master_view().epoch;
            backend.set_master_volume(40.0);
            backend.follow_volumes();
            backend.hold_ui_loop(Duration::from_secs(1));
            backend.poll();
            assert_eq!(backend.master_view().epoch, held, "{case}: the user's move");
            if volume_first {
                backend.set_output_level(SPEAKERS, 0.04);
                backend.follow_volumes();
                backend.poll();
                plug(&mut backend, form_factor::SPEAKERS);
            } else {
                plug(&mut backend, form_factor::SPEAKERS);
                backend.follow_volumes();
                backend.poll();
                backend.set_output_level(SPEAKERS, 0.04);
            }
            backend.follow_volumes();
            near(backend.master_volume(), 4.0);
            assert_ne!(backend.master_view().epoch, held, "{case}: the jack");
            let told = backend.poll();
            assert!(
                told.contains(&BackendEvent::MasterChanged),
                "{case}: {told:?}"
            );
        }
    }
}

// covers: S502
#[test]
fn another_default_output_at_the_same_number_lets_go_of_a_slider_the_user_holds() {
    for (stand_in, untagged) in [(false, false), (false, true), (true, false), (true, true)] {
        let case = format!("stand-in {stand_in}, untagged {untagged}");
        let mut backend = backend(untagged);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.7);
        backend.list_outputs().unwrap();
        let fakes = stand_in.then(|| with_stand_in(&mut backend));
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.stop();
        backend.poll();
        let held = backend.master_view().epoch;
        backend.set_default_output(HEADSET);
        if let Some((fake, _)) = &fakes {
            fake.0.borrow_mut().console = Some(HEADSET.to_owned());
        }
        follow_default(&mut backend);
        near(backend.master_volume(), 70.0);
        assert_ne!(backend.master_view().epoch, held, "{case}");
    }

    let (mut backend, ..) = started();
    let held = backend.master_view().epoch;
    backend.disconnect_output(SPEAKERS);
    follow_default(&mut backend);
    let gone = backend.master_view().epoch;
    assert_ne!(gone, held, "the speakers went under the stand-in");
    backend.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
    follow_default(&mut backend);
    near(backend.master_volume(), 70.0);
    assert_ne!(backend.master_view().epoch, gone, "and came back");
}

// covers: S502, S500
#[test]
fn a_master_moved_after_a_stop_before_the_fold_shows_moves_every_speaker_by_as_much() {
    for untagged in [false, true] {
        for stand_in in [false, true] {
            let case = format!("stand-in {stand_in}, untagged {untagged}");
            let mut backend = updated(50.0);
            backend.read_decibels(untagged);
            let _fakes = stand_in.then(|| with_stand_in(&mut backend));
            backend.delay_volume_writes();
            backend.start(&SourceId::WholeSystem).unwrap();
            let others = gain_db(&backend, DESK);
            let own = position_db(70.0) + row_db(60.0, position_db(50.0));
            backend.stop();
            near(backend.master_volume(), 70.0);
            backend.set_master_volume(60.0);
            all_show(&mut backend);
            backend.start(&SourceId::WholeSystem).unwrap();
            all_show(&mut backend);
            let moved = position_db(60.0) - position_db(70.0);
            let now = gain_db(&backend, DESK) - others;
            assert!((now - moved).abs() < 0.8, "{case}: the others by {now}");
            let now = speakers_db(&mut backend) - own;
            assert!((now - moved).abs() < 0.8, "{case}: the speakers by {now}");
        }
    }
}

// covers: S502
#[test]
fn a_master_moved_right_before_a_fold_that_shows_after_the_stop_counts_for_nothing() {
    for untagged in [false, true] {
        for stand_in in [false, true] {
            let case = format!("stand-in {stand_in}, untagged {untagged}");
            let mut backend = updated(50.0);
            backend.read_decibels(untagged);
            let _fakes = stand_in.then(|| with_stand_in(&mut backend));
            backend.set_master_volume(65.0);
            backend.follow_volumes();
            backend.delay_volume_writes();
            backend.start(&SourceId::WholeSystem).unwrap();
            let others = gain_db(&backend, DESK);
            backend.stop();
            while backend.apply_late_write() {
                backend.follow_volumes();
            }
            let folded = level(&mut backend, SPEAKERS) * 100.0;
            assert!(folded < 30.0, "{case}: {folded}");
            backend.start(&SourceId::WholeSystem).unwrap();
            let shown = backend.master_volume();
            assert!(
                (shown - folded).abs() < 0.6,
                "{case}: {shown}, not {folded}"
            );
            near(gain_db(&backend, DESK), others);
        }
    }
}

/// What the last fold left on disk: the master and the speakers' row.
type Disk = Arc<Mutex<Option<(StoredMaster, f64)>>>;

fn save_folds_on(backend: &mut MockBackend) -> Disk {
    let disk = Disk::default();
    let saved = disk.clone();
    backend.set_fold_saver(Box::new(move |master, row, _| {
        *saved.lock().unwrap() = Some((master.clone(), row));
        Ok(())
    }));
    disk
}

/// AudioSync killed and started again on the same outputs, with what it
/// wrote last through and `saved` as the speakers' part of the settings file,
/// or all it would have saved. Nothing is listed yet.
fn relaunched(
    old: &mut MockBackend,
    default: &str,
    saved: Option<(StoredMaster, f64)>,
) -> MockBackend {
    while old.apply_late_write() {}
    let (stored, row) = match saved {
        Some((stored, row)) => (Some(stored), row),
        None => (old.stored_master(), old.policy.settings(SPEAKERS).volume),
    };
    let mut backend = MockBackend::empty();
    backend.set_stored_master(stored);
    backend.set_master_volume(old.in_app_master());
    backend.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
    backend.connect_output(DESK, "Desk");
    backend.connect_output(HEADSET, "Headset");
    backend.connect_output_as(CABLE, "Cable", OutputKind::Virtual);
    backend.read_decibels(false);
    backend.set_default_output(default);
    for id in [SPEAKERS, HEADSET, CABLE] {
        let (level, muted) = volume(old, id);
        backend.set_output_level(id, level);
        backend.mute_output(id, muted);
    }
    backend.set_output_volume(SPEAKERS, row);
    backend.set_output_enabled(SPEAKERS, true).unwrap();
    backend.set_output_enabled(DESK, true).unwrap();
    backend
}

// covers: S502
#[test]
fn audiosync_killed_right_after_the_fold_doesnt_fold_again_at_the_next_launch() {
    for late in [false, true] {
        let mut backend = updated(50.0);
        backend.connect_output(HEADSET, "Headset");
        let disk = save_folds_on(&mut backend);
        if late {
            backend.delay_volume_writes();
        }
        backend.start(&SourceId::WholeSystem).unwrap();
        let saved = disk.lock().unwrap().take();
        let saved = saved.expect("the fold is saved at once");
        let heard = gain_db(&backend, DESK);
        let mut next = relaunched(&mut backend, SPEAKERS, Some(saved));
        let folded = level(&mut next, SPEAKERS);
        assert!(folded < 0.4, "{folded}");
        next.list_outputs().unwrap();
        next.start(&SourceId::WholeSystem).unwrap();
        next.poll();
        near(level(&mut next, SPEAKERS), folded);
        // The device rounded the write down after the save.
        let apart = heard - gain_db(&next, DESK);
        assert!((-0.02..1.0).contains(&apart), "late {late}: {apart}");
        near(next.policy.settings(SPEAKERS).volume, 100.0);
    }
}

// covers: S502, S506
#[test]
fn others_that_play_at_the_very_first_start_play_again_after_a_kill() {
    let mut backend = updated(50.0);
    plug(&mut backend, form_factor::SPEAKERS);
    follow_default(&mut backend);
    // No session before this jack left anybody waiting.
    silence(&mut backend, SPEAKERS, true);
    plug(&mut backend, form_factor::HEADPHONES);
    backend.follow_volumes();
    backend.mute_output(SPEAKERS, false);
    backend.follow_volumes();
    let disk = save_folds_on(&mut backend);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    let heard = gain_db(&backend, DESK);
    assert!(heard.is_finite(), "the desk plays");
    let (saved, _) = disk.lock().unwrap().take().expect("the fold is saved");
    assert!(!saved.silent, "the desk would wait after a kill");
}

// covers: S502, S506
#[test]
fn audiosync_killed_right_after_a_fold_keeps_the_others_silent_as_they_were() {
    for late in [false, true] {
        let mut backend = updated(50.0);
        backend.connect_output(HEADSET, "Headset");
        backend.set_default_output(HEADSET);
        backend.set_output_level(HEADSET, 0.8);
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        silence(&mut backend, HEADSET, true);
        if late {
            backend.delay_volume_writes();
        }
        let disk = save_folds_on(&mut backend);
        backend.set_default_output(SPEAKERS);
        follow_default(&mut backend);
        let saved = disk.lock().unwrap().take();
        let saved = saved.expect("the fold is saved at once");
        let mut next = relaunched(&mut backend, SPEAKERS, Some(saved));
        next.list_outputs().unwrap();
        next.start(&SourceId::WholeSystem).unwrap();
        next.poll();
        assert_eq!(gain_of(&next, DESK), Some(0.0), "late {late}");
        next.set_master_volume(40.0);
        assert!(gain_of(&next, DESK).unwrap() > 0.0, "late {late}");
    }
}

// covers: S496
#[test]
fn a_move_the_speaker_refuses_mid_stream_reaches_it_at_the_next_check() {
    let (mut backend, ..) = started();
    backend.refuse_volume_writes_to(SPEAKERS, true);
    backend.mute_output(CABLE, true);
    backend.follow_volumes();
    assert_eq!(gain_of(&backend, DESK), Some(0.0));
    assert_eq!(volume(&mut backend, SPEAKERS), (0.7, false));
    backend.refuse_volume_writes_to(SPEAKERS, false);
    follow_default(&mut backend);
    assert_eq!(volume(&mut backend, SPEAKERS), (0.7, true));

    backend.refuse_volume_writes_to(SPEAKERS, true);
    backend.set_master_volume(30.0);
    near(backend.master_volume(), 30.0);
    near(level(&mut backend, CABLE), 0.3);
    backend.refuse_volume_writes_to(SPEAKERS, false);
    follow_default(&mut backend);
    assert_eq!(volume(&mut backend, SPEAKERS), (0.3, false));
    near(gain_db(&backend, DESK), row_db(60.0, position_db(30.0)));
}

// covers: S212, S506
#[test]
fn a_running_stream_takes_the_master_a_late_settings_file_had() {
    let (mut before, ..) = started();
    before.set_master_volume(50.0);
    let mut file = before.stored_master().unwrap();
    file.k_db = -6.0;
    let (mut backend, ..) = started();
    backend.set_stored_master(Some(file));
    backend.restore_in_app_master(90.0);
    near(backend.in_app_master(), 90.0);
    backend.set_output_level(CABLE, 0.6);
    backend.follow_volumes();
    backend.poll();
    let others = position_db(60.0) - 6.0;
    near(gain_db(&backend, DESK), row_db(60.0, others));
    assert_eq!(volume(&mut backend, SPEAKERS), (0.6, false));
    assert_eq!(volume(&mut backend, CABLE), (0.6, false));
}

// covers: S498
#[test]
fn a_speaker_above_100_percent_keeps_its_channel_volumes_through_a_stream() {
    let mut backend = backend(true);
    let _fakes = with_stand_in(&mut backend);
    backend.set_output_level(SPEAKERS, 1.0);
    backend.split_channels(SPEAKERS, &[3.375, 1.0]);
    let writes = |backend: &MockBackend| {
        let record = backend.volume_record().writes();
        record.iter().filter(|write| write.id() == SPEAKERS).count()
    };
    let before = writes(&backend);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    assert_eq!(writes(&backend), before, "a start writes nothing to it");
    near(level(&mut backend, CABLE), 1.0);
    near(gain_db(&backend, DESK), row_db(60.0, 0.0));
    for muted in [true, false] {
        backend.mute_output(CABLE, muted);
        backend.follow_volumes();
        assert_eq!(volume(&mut backend, SPEAKERS), (1.0, muted));
    }
    backend.stop();
    let channels = backend.channels(SPEAKERS).unwrap();
    assert!((channels[0] - 3.375).abs() < 1e-3, "{channels:?}");
    assert!((channels[1] - 1.0).abs() < 1e-3, "{channels:?}");
}

// covers: S496
#[test]
fn a_stand_in_the_listing_leaves_out_is_followed_too() {
    let mut backend = backend(true);
    let _fakes = with_stand_in(&mut backend);
    backend.leave_out_of_the_listing(CABLE);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.set_output_level(CABLE, 0.3);
    backend.follow_volumes();
    near(backend.master_volume(), 30.0);
    near(level(&mut backend, SPEAKERS), 0.3);
    backend.mute_output(CABLE, true);
    backend.follow_volumes();
    assert_eq!(volume(&mut backend, SPEAKERS), (0.3, true));
    assert_eq!(gain_of(&backend, DESK), Some(0.0));
}

// covers: S495, S496, S497
#[test]
fn a_speaker_found_muted_or_at_0_comes_back_with_the_stand_in_and_stays_so_after_the_stop() {
    for untagged in [false, true] {
        for muted in [false, true] {
            let mut backend = backend(untagged);
            let _fakes = with_stand_in(&mut backend);
            if muted {
                backend.mute_output(SPEAKERS, true);
            } else {
                backend.set_output_level(SPEAKERS, 0.0);
            }
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            assert_eq!(gain_of(&backend, DESK), Some(0.0));
            if muted {
                assert_eq!(volume(&mut backend, CABLE), (0.7, true));
                backend.mute_output(CABLE, false);
            } else {
                assert_eq!(volume(&mut backend, CABLE), (0.0, false));
                backend.set_output_level(CABLE, 0.7);
            }
            backend.follow_volumes();
            assert_eq!(volume(&mut backend, SPEAKERS), (0.7, false));
            assert!(gain_of(&backend, SPEAKERS).unwrap() > 0.0);
            assert!(gain_of(&backend, DESK).unwrap() > 0.0);
            backend.stop();
            backend.poll();
            assert_eq!(volume(&mut backend, SPEAKERS), (0.7, false));
            near(level(&mut backend, CABLE), 0.33);
        }
    }
}

// covers: S496
#[test]
fn a_write_that_never_showed_swallows_no_later_move_of_the_user() {
    for stand_in in [false, true] {
        let mut backend = backend(true);
        let _fakes = stand_in.then(|| with_stand_in(&mut backend));
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.ignore_volume_writes(true);
        backend.set_master_volume(50.0);
        backend.hold_ui_loop(LATE_WRITE * 2);
        backend.follow_volumes();
        backend.ignore_volume_writes(false);
        let shown = if stand_in { CABLE } else { SPEAKERS };
        backend.set_output_level(shown, 0.5);
        backend.follow_volumes();
        near(level(&mut backend, SPEAKERS), 0.5);
        near(gain_db(&backend, DESK), row_db(60.0, position_db(50.0)));
    }
}

// covers: S502
#[test]
fn a_start_over_before_the_fold_shows_keeps_every_other_speaker() {
    for untagged in [false, true] {
        for stand_in in [false, true] {
            let mut backend = updated(50.0);
            backend.read_decibels(untagged);
            let _fakes = stand_in.then(|| with_stand_in(&mut backend));
            let others = row_db(60.0, position_db(50.0));
            backend.delay_volume_writes();
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.stop();
            backend.start(&SourceId::WholeSystem).unwrap();
            near(gain_db(&backend, DESK), others);
            while backend.apply_late_write() {
                backend.follow_volumes();
                near(gain_db(&backend, DESK), others);
            }
            let own = position_db(level(&mut backend, SPEAKERS) * 100.0);
            let heard = position_db(70.0) + row_db(60.0, position_db(50.0));
            let now = own + gain_db(&backend, SPEAKERS);
            assert!((now - heard).abs() < 0.8, "{now} and {heard}");
        }
    }
}

// covers: S493
#[test]
fn unmuting_at_0_brings_back_the_outputs_own_level_then_the_masters_then_one_step() {
    let (mut backend, ..) = started();
    backend.set_master_volume(64.0);
    backend.set_master_volume(0.0);
    backend.mute_master(false);
    near(backend.master_volume(), 64.0);
    near(level(&mut backend, SPEAKERS), 0.64);
    backend.stop();

    let mut kept = backend.stored_master().unwrap();
    let start_at_0 = |kept| {
        let mut backend = self::backend(false);
        backend.set_stored_master(Some(kept));
        backend.set_output_level(SPEAKERS, 0.0);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.mute_master(false);
        backend.master_volume()
    };
    near(start_at_0(kept.clone()), 64.0);
    kept.unmute.outputs.clear();
    kept.unmute.last = Some(30.0);
    near(start_at_0(kept.clone()), 30.0);
    kept.unmute.last = None;
    near(start_at_0(kept), 3.0);
}

// covers: S502
#[test]
fn a_mute_before_the_fold_shows_leaves_the_fold_alone() {
    for in_app in [false, true] {
        let mut backend = updated(50.0);
        let _fakes = with_stand_in(&mut backend);
        backend.delay_volume_writes();
        backend.start(&SourceId::WholeSystem).unwrap();
        let others = gain_db(&backend, DESK);
        for muted in [true, false] {
            if in_app {
                backend.mute_master(muted);
            } else {
                backend.apply_late_writes_to(CABLE);
                backend.mute_output(CABLE, muted);
                backend.follow_volumes();
            }
        }
        while backend.apply_late_write() {
            backend.follow_volumes();
        }
        assert!(level(&mut backend, SPEAKERS) < 0.3);
        near(gain_db(&backend, DESK), others);
    }
}

// covers: S506
#[test]
fn a_volume_set_right_before_a_stop_leaves_the_quieter_level_to_the_next_output() {
    for untagged in [false, true] {
        for asked in [11.0, 90.0] {
            let mut backend = backend(untagged);
            backend.connect_output(HEADSET, "Headset");
            backend.set_output_level(HEADSET, 0.5);
            backend.list_outputs().unwrap();
            backend.delay_volume_writes();
            backend.start(&SourceId::WholeSystem).unwrap();
            let last = 100.0 * level(&mut backend, SPEAKERS);
            backend.set_master_volume(asked);
            backend.stop();
            all_show(&mut backend);
            near(level(&mut backend, SPEAKERS), asked / 100.0);
            backend.set_default_output(HEADSET);
            follow_default(&mut backend);
            backend.start(&SourceId::WholeSystem).unwrap();
            let quieter = position_db(asked.min(last));
            near(gain_db(&backend, DESK), row_db(60.0, quieter));
        }
    }
}

/// Master goes up, and the user has the old level back in the system before
/// AudioSync hears of either: it reads like a write that hasn't shown.
// covers: S506
#[test]
fn a_raise_taken_back_right_before_a_stop_plays_nobody_louder_on_the_next_output() {
    for untagged in [false, true] {
        let mut backend = backend(untagged);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.5);
        backend.list_outputs().unwrap();
        backend.delay_volume_writes();
        backend.start(&SourceId::WholeSystem).unwrap();
        let last = level(&mut backend, SPEAKERS);
        backend.set_master_volume(98.0);
        backend.apply_late_writes_to(SPEAKERS);
        backend.set_output_level(SPEAKERS, last as f32 - 0.01);
        backend.follow_volumes();
        backend.stop();
        all_show(&mut backend);
        backend.set_default_output(HEADSET);
        follow_default(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        let (others, most) = (gain_db(&backend, DESK), position_db(100.0 * last));
        assert!(others <= row_db(60.0, most) + 0.02, "{others}");
    }
}

/// Master has been at `from`, goes through `drag` while the output shows it up
/// to `shows`, and stops there; the headset is the default at the next start.
fn stops_on_the_way(
    (untagged, stand_in): (bool, bool),
    from: f64,
    drag: &[f64],
    shows: f64,
) -> MockBackend {
    let mut backend = backend(untagged);
    backend.connect_output(HEADSET, "Headset");
    backend.set_output_level(HEADSET, 0.5);
    backend.list_outputs().unwrap();
    let switch = stand_in.then(|| with_stand_in(&mut backend));
    backend.delay_volume_writes();
    backend.start(&SourceId::WholeSystem).unwrap();
    all_show(&mut backend);
    backend.set_master_volume(from);
    all_show(&mut backend);
    for to in drag {
        backend.set_master_volume(*to);
    }
    let shown = if stand_in { CABLE } else { SPEAKERS };
    while (level(&mut backend, shown) - shows / 100.0).abs() > 0.001 {
        assert!(backend.apply_late_write());
    }
    let sent = backend.volume_record().writes().len();
    backend.stop();
    let asked = drag[drag.len() - 1] / 100.0;
    let louder = |write: &VolumeWrite| match write {
        VolumeWrite::Level { id, level } => id == SPEAKERS && f64::from(*level) > asked + 0.01,
        _ => false,
    };
    let writes = backend.volume_record().writes();
    assert!(!writes[sent..].iter().any(louder), "{writes:?}");
    all_show(&mut backend);
    starts_on_the_headset(&mut backend, switch.as_ref());
    backend
}

fn starts_on_the_headset(
    backend: &mut MockBackend,
    switch: Option<&(Shared<Fake>, Shared<Store>)>,
) {
    backend.set_default_output(HEADSET);
    if let Some((fake, _)) = switch {
        let mut fake = fake.0.borrow_mut();
        fake.console = Some(HEADSET.to_owned());
        fake.multimedia = Some(HEADSET.to_owned());
    }
    follow_default(backend);
    backend.start(&SourceId::WholeSystem).unwrap();
    all_show(backend);
}

const STOPS: [(bool, bool); 4] = [(false, false), (false, true), (true, false), (true, true)];

/// The stop's own read can't tell the 60 from the user's.
// covers: S506
#[test]
fn a_level_only_passed_as_the_stop_comes_plays_nobody_louder_on_the_next_output() {
    for host in STOPS {
        let mut backend = stops_on_the_way(host, 50.0, &[20.0, 60.0, 30.0], 60.0);
        near(level(&mut backend, SPEAKERS), 0.3);
        near(gain_db(&backend, DESK), row_db(60.0, position_db(30.0)));
    }
}

/// The output still shows the 30 % from before when Master is back there.
// covers: S506
#[test]
fn a_raise_taken_back_before_it_shows_plays_nobody_louder_on_the_next_output() {
    for host in STOPS {
        let mut backend = stops_on_the_way(host, 30.0, &[60.0, 30.0], 60.0);
        near(level(&mut backend, SPEAKERS), 0.3);
        near(gain_db(&backend, DESK), row_db(60.0, position_db(30.0)));
    }
}

/// AudioSync's own older write to the silent output is no move of the user's.
// covers: S496, S506
#[test]
fn a_level_only_passed_on_the_silent_output_as_the_stop_comes_isnt_copied_to_the_speaker() {
    for untagged in [false, true] {
        for passed in [0.0, 10.0] {
            let mut backend = stops_on_the_way((untagged, true), 50.0, &[passed, 20.0], passed);
            near(level(&mut backend, SPEAKERS), 0.2);
            near(gain_db(&backend, DESK), row_db(60.0, position_db(20.0)));
        }
    }
}

/// The silent output shows a level before the unmute written with it.
// covers: S496, S506
#[test]
fn a_move_out_of_a_mute_right_before_a_stop_unmutes_the_speaker_at_the_level_asked_for() {
    for untagged in [false, true] {
        let mut backend = backend(untagged);
        let _switch = with_stand_in(&mut backend);
        backend.delay_volume_writes();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.mute_master(true);
        all_show(&mut backend);
        backend.set_master_volume(10.0);
        backend.set_master_volume(20.0);
        while (level(&mut backend, CABLE) - 0.1).abs() > 0.001 {
            assert!(backend.apply_late_write());
        }
        assert!(volume(&mut backend, CABLE).1);
        backend.stop();
        all_show(&mut backend);
        near(level(&mut backend, SPEAKERS), 0.2);
        assert!(!volume(&mut backend, SPEAKERS).1);
    }
}

/// A stop gives the silent output its `own` level back, which shows only in
/// the next session, right before that one's stop. Returns where the speaker,
/// at `at` before, ends.
fn stops_again(untagged: bool, own: f32, at: f32, moves: Option<f64>) -> f64 {
    let mut backend = backend(untagged);
    let _switch = with_stand_in(&mut backend);
    backend.set_output_level(CABLE, own);
    backend.set_output_level(SPEAKERS, at);
    backend.start(&SourceId::WholeSystem).unwrap();
    all_show(&mut backend);
    near(level(&mut backend, CABLE), f64::from(at));
    backend.delay_volume_writes();
    backend.stop();
    backend.start(&SourceId::WholeSystem).unwrap();
    if let Some(to) = moves {
        backend.set_master_volume(to);
    }
    while (level(&mut backend, CABLE) - f64::from(own)).abs() > 0.001 {
        assert!(backend.apply_late_write());
    }
    backend.stop();
    all_show(&mut backend);
    level(&mut backend, SPEAKERS)
}

// covers: S496, S497, S506
#[test]
fn a_quick_second_stop_leaves_the_speaker_at_the_level_asked_for() {
    for untagged in [false, true] {
        near(stops_again(untagged, 0.33, 0.51, Some(47.0)), 0.47);
    }
}

// covers: S496, S497, S506
#[test]
fn a_quick_second_stop_plays_the_speaker_no_louder_where_the_silent_output_was_at_full_level() {
    for untagged in [false, true] {
        near(stops_again(untagged, 1.0, 0.2, None), 0.2);
    }
}

/// Stop, a start and Stop again in one go some time after a pull. Right before the last the silent
/// output shows its own level again, which is no move of the user's on the speakers.
// covers: S496, S497, S506, S525
#[test]
fn a_quick_second_stop_after_a_pull_leaves_the_speakers_as_quiet_as_they_went_down() {
    for untagged in [false, true] {
        for own in [1.0, 0.1] {
            let mut backend = backend(untagged);
            let (fake, _store) = with_stand_in(&mut backend);
            backend.set_output_level(CABLE, own);
            backend.set_output_level(SPEAKERS, 0.5);
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            headphones_in(&mut backend, &fake);
            backend.set_master_volume(30.0);
            all_show(&mut backend);
            let low = level(&mut backend, SPEAKERS);
            assert!(low < 0.45, "{low}");
            let others = gain_db(&backend, DESK);
            headphones_out(&mut backend, &fake);
            // The silent output stands in again only from the next start.
            backend.stop();
            lets_time_pass(&mut backend);
            backend.start(&SourceId::WholeSystem).unwrap();
            all_show(&mut backend);
            near(level(&mut backend, CABLE), low);
            backend.delay_volume_writes();
            backend.stop();
            backend.start(&SourceId::WholeSystem).unwrap();
            while (level(&mut backend, CABLE) - f64::from(own)).abs() > 0.001 {
                assert!(backend.apply_late_write());
            }
            backend.stop();
            all_show(&mut backend);
            near(level(&mut backend, SPEAKERS), low);
            backend.start(&SourceId::WholeSystem).unwrap();
            all_show(&mut backend);
            near(gain_db(&backend, DESK), others);
        }
    }
}

/// As [`a_move_out_of_a_mute_right_before_a_stop_unmutes_the_speaker_at_the_level_asked_for`], on
/// speakers AudioSync muted itself while the headphones were the default.
// covers: S496, S506, S526
#[test]
fn a_move_out_of_a_mute_after_a_pull_right_before_a_stop_unmutes_the_speakers_at_its_level() {
    for untagged in [false, true] {
        let (mut backend, fake) = speakers_at_50(&SourceId::WholeSystem, untagged);
        headphones_in(&mut backend, &fake);
        backend.mute_master(true);
        all_show(&mut backend);
        headphones_out(&mut backend, &fake);
        // The silent output stands in again only from the next start.
        backend.stop();
        lets_time_pass(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        all_show(&mut backend);
        assert!(volume(&mut backend, CABLE).1);
        assert!(volume(&mut backend, SPEAKERS).1);
        backend.delay_volume_writes();
        backend.set_master_volume(10.0);
        backend.set_master_volume(20.0);
        while (level(&mut backend, CABLE) - 0.1).abs() > 0.001 {
            assert!(backend.apply_late_write());
        }
        assert!(volume(&mut backend, CABLE).1);
        backend.stop();
        all_show(&mut backend);
        near(level(&mut backend, SPEAKERS), 0.2);
        assert!(!volume(&mut backend, SPEAKERS).1);
    }
}

/// A quit keeps a level that hasn't shown as a stop does.
// covers: S506
#[test]
fn a_volume_turned_down_right_before_a_quit_is_as_quiet_at_the_next_launch() {
    for (untagged, stand_in) in STOPS {
        let mut backend = backend(untagged);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.5);
        backend.list_outputs().unwrap();
        let _switch = stand_in.then(|| with_stand_in(&mut backend));
        backend.delay_volume_writes();
        backend.start(&SourceId::WholeSystem).unwrap();
        all_show(&mut backend);
        backend.set_master_volume(90.0);
        all_show(&mut backend);
        backend.set_master_volume(20.0);
        backend.shut_down();
        let mut next = relaunched(&mut backend, HEADSET, None);
        next.list_outputs().unwrap();
        next.start(&SourceId::WholeSystem).unwrap();
        near(gain_db(&next, DESK), row_db(60.0, position_db(20.0)));
    }
}

/// With Master's move shown, a louder level right after it is the user's.
// covers: S506
#[test]
fn a_raise_in_the_system_right_after_masters_move_shows_counts_at_a_stop() {
    for (untagged, stand_in) in STOPS {
        let mut backend = backend(untagged);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.5);
        backend.list_outputs().unwrap();
        let switch = stand_in.then(|| with_stand_in(&mut backend));
        backend.start(&SourceId::WholeSystem).unwrap();
        all_show(&mut backend);
        backend.set_master_volume(20.0);
        backend.follow_volumes();
        backend.hold_volume_notifications(true);
        backend.set_output_level(if stand_in { CABLE } else { SPEAKERS }, 0.6);
        backend.stop();
        backend.hold_volume_notifications(false);
        all_show(&mut backend);
        near(level(&mut backend, SPEAKERS), 0.6);
        starts_on_the_headset(&mut backend, switch.as_ref());
        near(gain_db(&backend, DESK), row_db(60.0, position_db(60.0)));
    }
}

/// A 0 gives the others no gain to keep, so the level asked for does. Where
/// it can't be told from the user's own, they wait for the next move.
// covers: S506
#[test]
fn a_zero_only_passed_as_the_stop_comes_keeps_the_level_asked_for() {
    for host in STOPS {
        let mut backend = stops_on_the_way(host, 50.0, &[0.0, 20.0], 0.0);
        let found = backend.master_volume();
        for to in [found + 10.0, found] {
            backend.set_master_volume(to);
            all_show(&mut backend);
        }
        near(gain_db(&backend, DESK), row_db(60.0, position_db(20.0)));
    }
}

/// Windows' curve is no closed formula, so a level that shows only after the
/// stop counts at the dB the output reads then.
// covers: S499, S506
#[test]
fn a_volume_that_shows_after_a_stop_counts_at_the_db_the_output_reads() {
    for stand_in in [false, true] {
        let mut backend = backend(false);
        backend.bend_volume_curve(0.5);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.5);
        backend.list_outputs().unwrap();
        let switch = stand_in.then(|| with_stand_in(&mut backend));
        backend.delay_volume_writes();
        backend.start(&SourceId::WholeSystem).unwrap();
        all_show(&mut backend);
        backend.set_master_volume(20.0);
        backend.stop();
        all_show(&mut backend);
        near(level(&mut backend, SPEAKERS), 0.2);
        backend.set_default_output(HEADSET);
        if let Some((fake, _)) = &switch {
            let mut fake = fake.0.borrow_mut();
            fake.console = Some(HEADSET.to_owned());
            fake.multimedia = Some(HEADSET.to_owned());
        }
        follow_default(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        near(
            gain_db(&backend, DESK),
            row_db(60.0, 0.5 * position_db(20.0)),
        );
    }
}

/// A read can take seconds while Windows audio hangs.
// covers: S506
#[test]
fn a_stop_ends_the_sound_before_it_reads_the_volume() {
    let mut backend = backend(false);
    backend.start(&SourceId::WholeSystem).unwrap();
    all_show(&mut backend);
    let record = backend.volume_record();
    let (reads, in_sound) = (record.reads().len(), record.reads_in_sound());
    backend.stop();
    assert!(record.reads().len() > reads, "the stop reads the volume");
    assert_eq!(record.reads_in_sound(), in_sound);
}

/// The user moves the system's slider or presses the keys and stops before
/// AudioSync is told, then starts on the headset.
fn moves_in_the_system_right_before_a_stop(untagged: bool) {
    for shown in [SPEAKERS, CABLE] {
        for to in [0.11, 0.9] {
            let mut backend = backend(untagged);
            backend.connect_output(HEADSET, "Headset");
            backend.set_output_level(HEADSET, 0.5);
            backend.list_outputs().unwrap();
            let switch = (shown == CABLE).then(|| with_stand_in(&mut backend));
            backend.start(&SourceId::WholeSystem).unwrap();
            all_show(&mut backend);
            backend.hold_volume_notifications(true);
            backend.set_output_level(shown, to);
            backend.stop();
            backend.hold_volume_notifications(false);
            all_show(&mut backend);
            near(level(&mut backend, SPEAKERS), f64::from(to));
            near(level(&mut backend, CABLE), 0.33);
            backend.set_default_output(HEADSET);
            if let Some((fake, _)) = &switch {
                let mut fake = fake.0.borrow_mut();
                fake.console = Some(HEADSET.to_owned());
                fake.multimedia = Some(HEADSET.to_owned());
            }
            follow_default(&mut backend);
            backend.start(&SourceId::WholeSystem).unwrap();
            all_show(&mut backend);
            let others = position_db(f64::from(to) * 100.0);
            near(gain_db(&backend, DESK), row_db(60.0, others));
        }
    }
}

// covers: S506
#[test]
fn on_windows_a_volume_key_right_before_a_stop_holds_on_the_next_output() {
    moves_in_the_system_right_before_a_stop(false);
}

// covers: S506
#[test]
fn on_linux_a_volume_key_right_before_a_stop_holds_on_the_next_output() {
    moves_in_the_system_right_before_a_stop(true);
}

// covers: S506
#[test]
fn a_level_only_passed_on_the_way_to_the_users_is_no_gain_to_keep() {
    for untagged in [false, true] {
        let mut backend = backend(untagged);
        backend.delay_volume_writes();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_master_volume(90.0);
        backend.set_master_volume(20.0);
        backend.apply_late_write();
        backend.follow_volumes();
        near(level(&mut backend, SPEAKERS), 0.9);
        backend.stop();
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.5);
        backend.set_default_output(HEADSET);
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        near(gain_db(&backend, DESK), row_db(60.0, position_db(20.0)));
    }
}

// covers: S506
#[test]
fn a_quieter_level_passed_on_the_way_to_the_users_leaves_the_others_as_low() {
    for untagged in [false, true] {
        let mut backend = backend(untagged);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.9);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.delay_volume_writes();
        backend.set_master_volume(40.0);
        backend.set_master_volume(30.0);
        backend.apply_late_write();
        backend.follow_volumes();
        near(level(&mut backend, SPEAKERS), 0.4);
        let others = gain_db(&backend, DESK);
        backend.set_default_output(HEADSET);
        follow_default(&mut backend);
        let now = gain_db(&backend, DESK);
        assert!(
            now < others + 0.02,
            "untagged {untagged}: {others} and {now} dB"
        );
    }
}

// covers: S506
#[test]
fn a_system_move_right_after_one_in_audiosync_is_the_gain_to_keep() {
    for untagged in [false, true] {
        let mut backend = backend(untagged);
        backend.connect_output(HEADSET, "Headset");
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.set_master_volume(30.0);
        backend.set_output_level(SPEAKERS, 0.6);
        backend.follow_volumes();
        let others = gain_db(&backend, DESK);
        backend.set_default_output(HEADSET);
        follow_default(&mut backend);
        near(gain_db(&backend, DESK), others);
    }
}

// covers: S506
#[test]
fn an_output_moved_and_muted_while_nothing_streams_keeps_the_others_silent() {
    let mut backend = backend(false);
    backend.connect_output(HEADSET, "Headset");
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.stop();
    backend.set_output_level(SPEAKERS, 0.3);
    backend.follow_volumes();
    silence(&mut backend, SPEAKERS, true);
    backend.set_default_output(HEADSET);
    follow_default(&mut backend);
    backend.mute_output(SPEAKERS, false);
    backend.set_default_output(SPEAKERS);
    follow_default(&mut backend);
    backend.start(&SourceId::WholeSystem).unwrap();
    assert_eq!(gain_of(&backend, DESK), Some(0.0));
    backend.set_master_volume(40.0);
    assert!(gain_of(&backend, DESK).unwrap() > 0.0);
}

/// A session that ended with the speakers at 0, which holds the others.
fn stopped_at_0() -> MockBackend {
    let mut backend = backend(false);
    backend.connect_output(HEADSET, "Headset");
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    silence(&mut backend, SPEAKERS, false);
    backend.stop();
    backend
}

fn others_after_a_start(mut backend: MockBackend) -> f32 {
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    gain_of(&backend, DESK).unwrap()
}

// covers: S506
#[test]
fn a_move_read_on_the_same_output_while_closed_or_idle_ends_the_wait_for_good() {
    for closed in [true, false] {
        let mut backend = stopped_at_0();
        backend.set_output_level(SPEAKERS, 0.4);
        if closed {
            backend = relaunched(&mut backend, SPEAKERS, None);
            backend.list_outputs().unwrap();
        } else {
            backend.follow_volumes();
        }
        backend.set_default_output(HEADSET);
        follow_default(&mut backend);
        assert!(others_after_a_start(backend) > 0.0, "closed {closed}");
    }
}

// covers: S506
#[test]
fn an_output_changed_before_the_move_is_read_or_still_muted_keeps_the_others_silent() {
    // Moved while AudioSync was closed, and another output at the launch.
    let mut backend = stopped_at_0();
    backend.set_output_level(SPEAKERS, 0.4);
    let mut backend = relaunched(&mut backend, HEADSET, None);
    backend.list_outputs().unwrap();
    assert_eq!(others_after_a_start(backend), 0.0, "never read");

    // Moved while closed and found muted, then another output.
    let mut backend = stopped_at_0();
    backend.set_output_level(SPEAKERS, 0.4);
    backend.mute_output(SPEAKERS, true);
    let mut backend = relaunched(&mut backend, SPEAKERS, None);
    backend.list_outputs().unwrap();
    let mut backend = relaunched(&mut backend, HEADSET, None);
    backend.list_outputs().unwrap();
    assert_eq!(others_after_a_start(backend), 0.0, "muted at the launch");

    // Muted and moved while idle, and another output at the next launch.
    let mut backend = stopped_at_0();
    silence(&mut backend, SPEAKERS, true);
    backend.set_output_level(SPEAKERS, 0.4);
    backend.follow_volumes();
    let mut backend = relaunched(&mut backend, HEADSET, None);
    backend.list_outputs().unwrap();
    assert_eq!(others_after_a_start(backend), 0.0, "muted while idle");
}

// covers: S506
#[test]
fn a_level_set_on_a_muted_output_before_a_kill_is_the_gain_to_keep() {
    let [stays, killed] = [false, true].map(|killed| {
        let mut backend = stopped_at_0();
        backend.mute_output(SPEAKERS, true);
        backend.follow_volumes();
        backend.set_output_level(SPEAKERS, 0.1);
        backend.follow_volumes();
        if killed {
            backend = relaunched(&mut backend, SPEAKERS, None);
            backend.list_outputs().unwrap();
        }
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.set_default_output(HEADSET);
        follow_default(&mut backend);
        assert_eq!(gain_of(&backend, DESK), Some(0.0), "killed {killed}");
        backend.set_output_level(HEADSET, 0.4);
        backend.follow_volumes();
        gain_db(&backend, DESK)
    });
    near(killed, stays);
}

// covers: S505, S506
#[test]
fn a_computer_at_0_stays_at_0_when_its_speaker_is_unplugged_and_comes_up_from_quiet() {
    for untagged in [false, true] {
        let mut backend = backend(untagged);
        let _fakes = with_stand_in(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        silence(&mut backend, CABLE, false);
        backend.disconnect_output(SPEAKERS);
        follow_default(&mut backend);
        assert_eq!(volume(&mut backend, CABLE), (0.0, false));
        assert_eq!(gain_of(&backend, DESK), Some(0.0));
        backend.set_output_level(CABLE, 0.02);
        backend.follow_volumes();
        near(backend.master_volume(), 2.0);
        near(gain_db(&backend, DESK), row_db(60.0, position_db(2.0)));
    }
}

// covers: S212, S505, S506
#[test]
fn a_late_settings_file_ends_no_wait_of_the_others_and_raises_no_slider() {
    let file = StoredMaster {
        output: Some(HEADSET.to_owned()),
        system_volume: true,
        gain_db: Some(-20.0),
        position: 0.8,
        folded: [SPEAKERS.to_owned(), HEADSET.to_owned()].into(),
        ..StoredMaster::default()
    };
    for (readable, muted) in [(true, true), (false, true), (false, false)] {
        let case = format!("readable {readable}, muted {muted}");
        let mut backend = backend(false);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.5);
        if !readable {
            backend.hide_output_volume(HEADSET);
        }
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        if muted {
            silence(&mut backend, SPEAKERS, true);
        }
        backend.disconnect_output(SPEAKERS);
        backend.set_default_output(HEADSET);
        follow_default(&mut backend);
        backend.set_stored_master(Some(file.clone()));
        backend.restore_in_app_master(90.0);
        follow_default(&mut backend);
        if muted {
            assert_eq!(gain_of(&backend, DESK), Some(0.0), "{case}");
            assert_eq!(backend.master_view().silence, MasterSilence::Held);
        }
        if readable {
            backend.set_master_volume(40.0);
            assert!(gain_of(&backend, DESK).unwrap() > 0.0, "{case}");
        } else {
            if muted {
                assert_eq!(backend.master_volume(), 0.0);
                backend.mute_master(false);
            }
            near(backend.master_volume(), master_for_gain(-20.0));
            near(backend.stored_master().unwrap().gain_db.unwrap(), -20.0);
        }
        if !readable && !muted {
            near(gain_db(&backend, DESK), row_db(60.0, -20.0));
        }
    }

    // The stand-in's slider is a gain on every speaker.
    for position in [0.2, 0.9] {
        let mut backend = backend(false);
        let _fakes = with_stand_in(&mut backend);
        backend.hide_output_volume(SPEAKERS);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.set_output_level(CABLE, position);
        backend.follow_volumes();
        backend.set_stored_master(Some(file.clone()));
        backend.restore_in_app_master(90.0);
        follow_default(&mut backend);
        let stands = f64::from(position).min(master_for_gain(-20.0) / 100.0);
        near(level(&mut backend, CABLE), stands);
        near(
            gain_db(&backend, DESK),
            row_db(60.0, position_db(stands * 100.0)),
        );
    }
}

// covers: S506
#[test]
fn a_small_step_made_while_closed_ends_the_wait() {
    for to in [0.792, 0.8] {
        let mut backend = backend(false);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.8);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        silence(&mut backend, SPEAKERS, true);
        backend.set_default_output(HEADSET);
        follow_default(&mut backend);
        backend.stop();
        backend.set_output_level(HEADSET, to);
        let mut backend = relaunched(&mut backend, HEADSET, None);
        backend.list_outputs().unwrap();
        assert_eq!(others_after_a_start(backend) > 0.0, to < 0.8, "to {to}");
    }
}

// covers: S499, S506
#[test]
fn a_jack_found_muted_right_after_a_move_of_the_master_silences_the_others() {
    let mut backend = backend(false);
    plug(&mut backend, form_factor::SPEAKERS);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.set_master_volume(50.0);
    let heard = gain_db(&backend, DESK);
    plug(&mut backend, form_factor::HEADPHONES);
    backend.set_output_level(SPEAKERS, 0.9);
    backend.mute_output(SPEAKERS, true);
    backend.follow_volumes();
    assert_eq!(gain_of(&backend, DESK), Some(0.0));
    assert_eq!(backend.master_view().silence, MasterSilence::Muted);
    backend.mute_master(false);
    near(gain_db(&backend, DESK), heard);
}

// covers: S506
#[test]
fn a_jack_whose_volume_and_mute_come_one_by_one_keeps_the_others_silent() {
    for streams in [true, false] {
        for volume_first in [true, false] {
            let mut backend = backend(false);
            plug(&mut backend, form_factor::SPEAKERS);
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            if !streams {
                backend.stop();
            }
            silence(&mut backend, SPEAKERS, true);
            for (jack, level) in [(JACKS[1], 0.4), (JACKS[0], 0.7)] {
                backend.hold_ui_loop(LATE_WRITE * 2);
                backend.follow_volumes();
                if !volume_first {
                    plug(&mut backend, jack);
                    backend.follow_volumes();
                }
                backend.set_output_level(SPEAKERS, level);
                backend.follow_volumes();
                if volume_first {
                    plug(&mut backend, jack);
                    backend.follow_volumes();
                }
                backend.mute_output(SPEAKERS, false);
                backend.follow_volumes();
                if jack == JACKS[1] {
                    backend.mute_output(SPEAKERS, true);
                    backend.follow_volumes();
                }
            }
            if !streams {
                backend.start(&SourceId::WholeSystem).unwrap();
            }
            let case = format!("streams {streams}, volume first {volume_first}");
            assert_eq!(gain_of(&backend, DESK), Some(0.0), "{case}");
            backend.hold_ui_loop(LATE_WRITE * 2);
            backend.set_output_level(SPEAKERS, 0.5);
            backend.follow_volumes();
            assert!(gain_of(&backend, DESK).unwrap() > 0.0, "{case}");
        }
    }
}

// covers: S506
#[test]
fn a_move_right_before_another_jack_is_the_level_the_others_keep() {
    for order in 0..3 {
        let mut backend = backend(false);
        plug(&mut backend, JACKS[0]);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.set_output_level(SPEAKERS, 0.3);
        backend.follow_volumes();
        let heard = gain_db(&backend, DESK);
        // The jack before its level, along with it, or after it.
        if order != 2 {
            plug(&mut backend, JACKS[1]);
        }
        if order == 0 {
            backend.follow_volumes();
        }
        backend.set_output_level(SPEAKERS, 0.9);
        backend.follow_volumes();
        if order == 2 {
            plug(&mut backend, JACKS[1]);
            backend.follow_volumes();
        }
        let now = gain_db(&backend, DESK);
        assert!(
            (now - heard).abs() < 0.02,
            "order {order}: {now} and {heard}"
        );
    }
}

// covers: S506
#[test]
fn a_jack_whose_channels_come_one_by_one_raises_no_other_speaker() {
    for order in 0..3 {
        for muted in [false, true] {
            let mut backend = backend(false);
            plug(&mut backend, JACKS[0]);
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            let heard = gain_db(&backend, DESK);
            if muted {
                silence(&mut backend, SPEAKERS, true);
            }
            backend.hold_ui_loop(LATE_WRITE * 2);
            for (part, level) in [0.8, 0.9].into_iter().enumerate() {
                if part == order {
                    plug(&mut backend, JACKS[1]);
                    backend.follow_volumes();
                }
                backend.set_output_level(SPEAKERS, level);
                backend.follow_volumes();
            }
            if order == 2 {
                plug(&mut backend, JACKS[1]);
                backend.follow_volumes();
            }
            backend.mute_output(SPEAKERS, false);
            backend.follow_volumes();
            let case = format!("order {order}, muted {muted}");
            if muted {
                assert_eq!(gain_of(&backend, DESK), Some(0.0), "{case}");
            } else {
                let now = gain_db(&backend, DESK);
                assert!(now < heard + 0.02, "{case}: {now} over {heard}");
            }
        }
    }
}

// covers: S506
#[test]
fn an_output_back_under_a_new_id_keeps_the_others_waiting() {
    const AGAIN: &str = "{0.0.0.00000000}.again";
    for stand_in in [true, false] {
        for streams in [true, false] {
            let mut backend = backend(false);
            backend.connect_output(HEADSET, "Headset");
            backend.set_default_output(HEADSET);
            let fakes = stand_in.then(|| with_stand_in(&mut backend));
            let console = |id: &str| {
                if let Some((fake, _)) = &fakes {
                    fake.0.borrow_mut().console = Some(id.to_owned());
                }
            };
            console(HEADSET);
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            silence(&mut backend, if stand_in { CABLE } else { HEADSET }, true);
            backend.set_default_output(SPEAKERS);
            console(SPEAKERS);
            follow_default(&mut backend);
            assert_eq!(gain_of(&backend, DESK), Some(0.0));
            if !streams {
                backend.stop();
            }
            backend.disconnect_output(SPEAKERS);
            follow_default(&mut backend);
            backend.connect_output_as(AGAIN, "Speakers", OutputKind::BuiltIn);
            backend.set_output_level(AGAIN, 0.4);
            backend.set_default_output(AGAIN);
            console(AGAIN);
            follow_default(&mut backend);
            if !streams {
                backend.start(&SourceId::WholeSystem).unwrap();
                backend.poll();
            }
            let case = format!("stand-in {stand_in}, streams {streams}");
            assert_eq!(gain_of(&backend, DESK), Some(0.0), "{case}");
        }
    }
}

// covers: S496, S506
#[test]
fn a_level_passed_before_the_stand_ins_own_move_is_known_is_no_gain_to_keep() {
    let mut backend = backend(true);
    let _fakes = with_stand_in(&mut backend);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.delay_volume_writes();
    let kept = |backend: &mut MockBackend| backend.stored_master().unwrap().gain_db.unwrap();
    let heard = kept(&mut backend);
    backend.set_master_volume(0.0);
    backend.set_master_volume(21.0);
    backend.apply_late_writes_to(CABLE);
    // It reads as the write of 0 before it until that had its time.
    backend.set_output_level(CABLE, 0.0);
    backend.follow_volumes();
    while backend.apply_late_write() {
        backend.follow_volumes();
    }
    backend.hold_ui_loop(LATE_WRITE * 2);
    backend.follow_volumes();
    while backend.apply_late_write() {
        backend.follow_volumes();
    }
    assert_eq!(level(&mut backend, SPEAKERS), 0.0);
    near(kept(&mut backend), heard);
}

// covers: S496
#[test]
fn a_move_of_the_stand_in_right_after_the_start_reaches_the_speaker() {
    let mut backend = backend(true);
    let _fakes = with_stand_in(&mut backend);
    backend.delay_volume_writes();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.apply_late_writes_to(CABLE);
    // Back where it was before AudioSync's write was read as shown.
    backend.set_output_level(CABLE, 0.33);
    backend.follow_volumes();
    backend.hold_ui_loop(LATE_WRITE * 2);
    backend.follow_volumes();
    while backend.apply_late_write() {
        backend.follow_volumes();
    }
    near(level(&mut backend, SPEAKERS), 0.33);
}

// covers: S496
#[test]
fn a_mute_that_looked_like_audiosyncs_own_silences_the_others_once_it_stands() {
    let mut backend = backend(true);
    let _fakes = with_stand_in(&mut backend);
    silence(&mut backend, SPEAKERS, true);
    backend.hold_ui_loop(LATE_WRITE * 2);
    backend.follow_volumes();
    backend.set_master_volume(50.0);
    // As the level of that write reads before its unmute.
    backend.mute_output(SPEAKERS, true);
    backend.follow_volumes();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.hold_ui_loop(LATE_WRITE * 2);
    backend.follow_volumes();
    assert_eq!(gain_of(&backend, DESK), Some(0.0));
    assert!(volume(&mut backend, CABLE).1);
    assert!(volume(&mut backend, SPEAKERS).1);
}

// covers: S496
#[test]
fn a_stand_in_still_on_its_way_to_0_gets_the_level_back() {
    let mut backend = backend(false);
    let _fakes = with_stand_in(&mut backend);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.hold_ui_loop(LATE_WRITE * 2);
    backend.follow_volumes();
    let shown = level(&mut backend, CABLE);
    backend.delay_volume_writes();
    backend.refuse_volume_writes_to(SPEAKERS, true);
    backend.set_master_volume(0.0);
    backend.set_master_volume(shown * 100.0);
    while backend.apply_late_write() {
        backend.follow_volumes();
    }
    near(level(&mut backend, CABLE), shown);
}

// covers: S212, S502, S506
#[test]
fn a_fold_saved_while_the_others_wait_keeps_them_waiting_after_a_kill() {
    let mut backend = backend(false);
    let disk = save_folds_on(&mut backend);
    backend.connect_output(HEADSET, "Headset");
    backend.set_output_level(HEADSET, 0.8);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    silence(&mut backend, SPEAKERS, true);
    backend.set_default_output(HEADSET);
    follow_default(&mut backend);
    assert_eq!(backend.master_view().silence, MasterSilence::Held);
    disk.lock().unwrap().take();
    backend.set_stored_master(Some(StoredMaster {
        output: Some(SPEAKERS.to_owned()),
        system_volume: true,
        gain_db: Some(-20.0),
        position: 0.7,
        folded: [SPEAKERS.to_owned()].into(),
        ..StoredMaster::default()
    }));
    follow_default(&mut backend);
    assert_eq!(backend.master_view().silence, MasterSilence::Held);
    let (saved, _) = disk.lock().unwrap().take().expect("the fold was saved");
    assert!(saved.silent);
}

// covers: S212, S502, S506
#[test]
fn others_silent_before_a_late_settings_file_stay_so_over_a_stop_and_a_start() {
    // The fold shows only once it plays again, or already between the two.
    for shows in [false, true] {
        let mut backend = backend(false);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.8);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        silence(&mut backend, SPEAKERS, true);
        backend.set_default_output(HEADSET);
        follow_default(&mut backend);
        backend.delay_volume_writes();
        backend.set_stored_master(Some(StoredMaster {
            output: Some(SPEAKERS.to_owned()),
            system_volume: true,
            gain_db: Some(-20.0),
            position: 0.7,
            folded: [SPEAKERS.to_owned()].into(),
            ..StoredMaster::default()
        }));
        follow_default(&mut backend);
        assert!(backend.oldest_late_write().is_some(), "no fold on its way");
        assert_eq!(gain_of(&backend, DESK), Some(0.0), "before the stop");
        backend.stop();
        if shows {
            all_show(&mut backend);
        }
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(gain_of(&backend, DESK), Some(0.0), "shows {shows}");
        assert_eq!(backend.master_view().silence, MasterSilence::Held);
        all_show(&mut backend);
        assert_eq!(gain_of(&backend, DESK), Some(0.0), "shows {shows}");
        // The user's next move brings them back, from the file's level.
        backend.set_master_volume(10.0);
        all_show(&mut backend);
        let others = gain_db(&backend, DESK) - row_db(60.0, 0.0);
        assert!(others.is_finite() && others < -20.0, "{others}");
    }
}

// covers: S502, S506
#[test]
fn a_move_that_ended_the_silence_before_the_fold_shows_lasts_over_a_stop_and_a_start() {
    let played = [false, true].map(|stops| {
        let mut backend = updated(50.0);
        backend.read_decibels(true);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.8);
        backend.set_output_enabled(HEADSET, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        silence(&mut backend, SPEAKERS, true);
        backend.delay_volume_writes();
        backend.set_default_output(HEADSET);
        follow_default(&mut backend);
        assert!(backend.oldest_late_write().is_some(), "no fold on its way");
        assert_eq!(gain_of(&backend, DESK), Some(0.0), "before the move");
        backend.set_master_volume(30.0);
        if stops {
            backend.stop();
            backend.start(&SourceId::WholeSystem).unwrap();
        }
        all_show(&mut backend);
        gain_db(&backend, DESK)
    });
    near(played[1], played[0]);
}

// covers: S212, S506
#[test]
fn a_late_settings_file_plays_no_speaker_louder_than_the_user_has_it() {
    for (output, k_db) in [(SPEAKERS, 15.0), (HEADSET, 0.0)] {
        let mut backend = backend(false);
        backend.connect_output(HEADSET, "Headset");
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.set_master_volume(20.0);
        let turned_down = gain_db(&backend, DESK);
        backend.set_stored_master(Some(StoredMaster {
            output: Some(output.to_owned()),
            system_volume: true,
            k_db,
            anchor_db: position_db(70.0),
            gain_db: Some(-5.0),
            position: 0.7,
            folded: [SPEAKERS.to_owned(), HEADSET.to_owned()].into(),
            ..StoredMaster::default()
        }));
        backend.restore_in_app_master(100.0);
        follow_default(&mut backend);
        near(gain_db(&backend, DESK), turned_down);
        backend.stop();
        backend.start(&SourceId::WholeSystem).unwrap();
        near(gain_db(&backend, DESK), turned_down);
    }
    // Neither does one from before the update, whose master is AudioSync's own.
    let mut backend = backend(false);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.set_master_volume(20.0);
    let turned_down = gain_db(&backend, DESK);
    backend.set_stored_master(None);
    backend.restore_in_app_master(100.0);
    follow_default(&mut backend);
    let now = gain_db(&backend, DESK);
    assert!(now <= turned_down + 0.02, "{now}, not {turned_down}");
}

// covers: S212, S506
#[test]
fn a_move_before_a_late_settings_file_ends_the_silence_it_tells_of() {
    for output in [SPEAKERS, HEADSET] {
        let mut backend = backend(false);
        backend.connect_output(HEADSET, "Headset");
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.set_master_volume(50.0);
        let heard = gain_db(&backend, DESK);
        backend.set_stored_master(Some(StoredMaster {
            output: Some(output.to_owned()),
            system_volume: true,
            gain_db: Some(-5.0),
            position: 0.5,
            silent: true,
            folded: [SPEAKERS.to_owned(), HEADSET.to_owned()].into(),
            ..StoredMaster::default()
        }));
        backend.restore_in_app_master(100.0);
        follow_default(&mut backend);
        near(gain_db(&backend, DESK), heard);
    }
}

// covers: S212, S506
#[test]
fn an_unmute_before_a_late_settings_file_ends_the_silence_it_tells_of() {
    for in_the_system in [true, false] {
        let mut backend = backend(false);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        let heard = gain_db(&backend, DESK);
        silence(&mut backend, SPEAKERS, true);
        assert_eq!(gain_of(&backend, DESK), Some(0.0));
        if in_the_system {
            backend.mute_output(SPEAKERS, false);
            backend.follow_volumes();
        } else {
            backend.mute_master(false);
        }
        near(gain_db(&backend, DESK), heard);
        backend.set_stored_master(Some(StoredMaster {
            output: Some(SPEAKERS.to_owned()),
            system_volume: true,
            k_db: 60.0,
            anchor_db: -60.0,
            gain_db: Some(-5.0),
            position: 0.7,
            silent: true,
            folded: [SPEAKERS.to_owned()].into(),
            ..StoredMaster::default()
        }));
        backend.restore_in_app_master(100.0);
        follow_default(&mut backend);
        near(gain_db(&backend, DESK), heard);
    }
}

// covers: S212, S506
#[test]
fn a_wait_over_a_late_settings_file_ends_at_the_level_its_offset_gives() {
    let here = position_db(29.0);
    // The file has the others lower here than they last played, or as loud.
    for (k_db, gain_db_then, lower) in [(22.6, 21.1, 22.6), (35.0, -6.6, -here)] {
        let mut backend = backend(false);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.29);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.set_master_volume(100.0);
        near(gain_db(&backend, DESK), row_db(60.0, 0.0));
        silence(&mut backend, SPEAKERS, true);
        backend.set_default_output(HEADSET);
        follow_default(&mut backend);
        backend.set_stored_master(Some(StoredMaster {
            output: Some(HEADSET.to_owned()),
            system_volume: true,
            k_db,
            anchor_db: -40.0,
            gain_db: Some(gain_db_then),
            position: 0.29,
            folded: [SPEAKERS.to_owned(), HEADSET.to_owned()].into(),
            ..StoredMaster::default()
        }));
        backend.restore_in_app_master(100.0);
        follow_default(&mut backend);
        backend.set_output_level(SPEAKERS, 0.29);
        backend.mute_output(SPEAKERS, false);
        backend.set_default_output(SPEAKERS);
        follow_default(&mut backend);
        assert_eq!(backend.master_view().silence, MasterSilence::Held);
        backend.set_master_volume(24.0);
        near(
            gain_db(&backend, DESK),
            row_db(60.0, lower + position_db(24.0)),
        );
    }
}

// covers: S212, S506
#[test]
fn a_move_before_the_start_counts_too_when_a_settings_file_is_read_late() {
    for silent in [false, true] {
        let mut backend = backend(false);
        follow_default(&mut backend);
        backend.set_master_volume(20.0);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        let heard = gain_db(&backend, DESK);
        near(heard, row_db(60.0, position_db(20.0)));
        backend.set_stored_master(Some(StoredMaster {
            output: Some(SPEAKERS.to_owned()),
            system_volume: true,
            k_db: 15.0,
            anchor_db: -40.0,
            gain_db: Some(-5.0),
            position: 0.2,
            silent,
            folded: [SPEAKERS.to_owned()].into(),
            ..StoredMaster::default()
        }));
        backend.restore_in_app_master(100.0);
        follow_default(&mut backend);
        near(gain_db(&backend, DESK), heard);
    }
}

// covers: S506
#[test]
fn setting_master_to_the_number_it_shows_brings_the_silent_speakers_back() {
    for (number, streams) in [(50.0, true), (50.0, false), (29.0, true), (29.0, false)] {
        let mut backend = backend(false);
        backend.set_output_level(SPEAKERS, (number / 100.0) as f32);
        follow_default(&mut backend);
        let position = level(&mut backend, SPEAKERS);
        let heard = position_db(number) + 5.0;
        backend.set_stored_master(Some(StoredMaster {
            output: Some(SPEAKERS.to_owned()),
            system_volume: true,
            k_db: 5.0,
            anchor_db: -40.0,
            gain_db: Some(heard),
            position,
            silent: true,
            folded: [SPEAKERS.to_owned()].into(),
            ..StoredMaster::default()
        }));
        follow_default(&mut backend);
        if streams {
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            assert_eq!(backend.master_view().silence, MasterSilence::Held);
        }
        backend.set_master_volume(number);
        if !streams {
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
        }
        near(gain_db(&backend, DESK), row_db(60.0, heard));
    }
}

// covers: S506
#[test]
fn a_low_volume_right_after_another_jack_takes_no_other_speaker_down() {
    let mut backend = backend(false);
    plug(&mut backend, JACKS[0]);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.set_output_level(SPEAKERS, 0.6);
    backend.follow_volumes();
    let heard = gain_db(&backend, DESK);
    plug(&mut backend, JACKS[1]);
    backend.follow_volumes();
    for level in [0.3, 0.1] {
        backend.set_output_level(SPEAKERS, level);
        backend.follow_volumes();
    }
    let now = gain_db(&backend, DESK);
    assert!((now - heard).abs() < 0.02, "{now} and {heard}");
}

// covers: S496
#[test]
fn the_stand_in_comes_to_a_level_set_back_right_before_the_start() {
    for (master, late) in [(85.0, false), (30.0, false), (85.0, true)] {
        let back = 0.7;
        let mut backend = backend(true);
        let _fakes = with_stand_in(&mut backend);
        backend.poll();
        backend.set_master_volume(master);
        // Both moves arrive as one: no level between them was read.
        backend.set_output_level(SPEAKERS, back);
        if late {
            backend.delay_volume_writes();
        }
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.follow_volumes();
        for _ in 0..2 {
            while backend.apply_late_write() {
                backend.follow_volumes();
            }
            backend.hold_ui_loop(LATE_WRITE * 2);
            backend.follow_volumes();
        }
        near(level(&mut backend, SPEAKERS), f64::from(back));
        near(level(&mut backend, CABLE), f64::from(back));
        near(backend.master_volume(), f64::from(back) * 100.0);
    }
}

// covers: S496
#[test]
fn what_the_last_session_wrote_to_the_stand_in_moves_no_speaker_after_the_next_start() {
    let mut backend = backend(true);
    let _fakes = with_stand_in(&mut backend);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.delay_volume_writes();
    backend.stop();
    backend.hold_ui_loop(LATE_WRITE / 5);
    backend.set_output_level(SPEAKERS, 0.5);
    backend.follow_volumes();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.stop();
    backend.set_output_level(SPEAKERS, 0.3);
    backend.mute_output(SPEAKERS, true);
    backend.follow_volumes();
    // The first session's level and mute show only now, the second one's
    // after the next start.
    for _ in 0..2 {
        assert!(backend.apply_late_write());
    }
    near(level(&mut backend, CABLE), 0.33);
    backend.hold_ui_loop(LATE_WRITE * 9 / 10);
    backend.start(&SourceId::WholeSystem).unwrap();
    while backend.apply_late_write() {
        backend.follow_volumes();
        assert_eq!(volume(&mut backend, SPEAKERS), (0.3, true));
    }
    all_show(&mut backend);
    assert_eq!(volume(&mut backend, SPEAKERS), (0.3, true));
    assert_eq!(volume(&mut backend, CABLE), (0.3, true));
}

/// Starts with a fold that shows only after half a second, and leaves the
/// stand-in on the level from before it, which it shows as late.
fn late_fold_behind_a_stand_in(backend: &mut MockBackend) {
    backend.delay_volume_writes();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.hold_ui_loop(LATE_WRITE * 2);
    backend.follow_volumes();
    while level(backend, SPEAKERS) > 0.3 {
        assert!(backend.apply_late_write(), "the fold never shows");
        backend.follow_volumes();
    }
    while level(backend, CABLE) < 0.6 {
        assert!(backend.apply_late_write(), "no level from before the fold");
        backend.follow_volumes();
    }
}

// covers: S496, S502
#[test]
fn a_stand_in_that_shows_the_level_from_before_the_fold_late_raises_nothing() {
    for muted in [false, true] {
        let mut backend = updated(50.0);
        backend.read_decibels(true);
        let _fakes = with_stand_in(&mut backend);
        late_fold_behind_a_stand_in(&mut backend);
        let others = gain_db(&backend, DESK);
        if muted {
            backend.mute_master(true);
        }
        backend.hold_ui_loop(LATE_WRITE * 2);
        backend.follow_volumes();
        all_show(&mut backend);
        for id in [SPEAKERS, CABLE] {
            let (at, mute) = volume(&mut backend, id);
            assert!(at < 0.3, "{id} is at {at}, muted {muted}");
            assert_eq!(mute, muted, "{id}");
        }
        if !muted {
            near(gain_db(&backend, DESK), others);
        }
    }
}

// covers: S496, S502
#[test]
fn a_stand_in_the_user_turns_up_right_after_the_fold_is_followed() {
    // The first is the level found.
    for to in [0.7, 0.6] {
        let mut backend = updated(50.0);
        backend.read_decibels(true);
        let _fakes = with_stand_in(&mut backend);
        late_fold_behind_a_stand_in(&mut backend);
        while backend.apply_late_write() {
            backend.follow_volumes();
        }
        backend.set_output_level(CABLE, to);
        backend.follow_volumes();
        all_show(&mut backend);
        near(level(&mut backend, SPEAKERS), f64::from(to));
    }
}

// covers: S502, S506
#[test]
fn a_slider_taken_on_another_jack_before_the_start_counts_for_nothing_after_it() {
    let mut backend = backend(false);
    plug(&mut backend, JACKS[0]);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.stop();
    // Both jacks at 0, so the slider keeps its number.
    silence(&mut backend, SPEAKERS, false);
    plug(&mut backend, JACKS[1]);
    backend.follow_volumes();
    backend.hold_ui_loop(LATE_WRITE * 2);
    backend.set_output_level(SPEAKERS, 0.4);
    backend.follow_volumes();
    let (number, taken) = (backend.master_volume(), backend.master_view().epoch);
    backend.start(&SourceId::WholeSystem).unwrap();
    near(backend.master_volume(), number);
    assert_ne!(backend.master_view().epoch, taken);
}

// covers: S502, S506
#[test]
fn a_move_up_from_0_that_shows_only_after_a_stop_and_a_start_keeps_the_others_level() {
    let mut backend = updated(50.0);
    backend.connect_output(HEADSET, "Headset");
    backend.set_output_level(HEADSET, 0.8);
    backend.delay_volume_writes();
    backend.start(&SourceId::WholeSystem).unwrap();
    all_show(&mut backend);
    let (number, others) = (backend.master_volume(), gain_db(&backend, DESK));
    silence(&mut backend, SPEAKERS, false);
    backend.set_master_volume(20.0);
    backend.stop();
    backend.start(&SourceId::WholeSystem).unwrap();
    all_show(&mut backend);
    let others = others + position_db(20.0) - position_db(number);
    near(gain_db(&backend, DESK), others);
    backend.hold_ui_loop(Duration::from_secs(10));
    backend.follow_volumes();
    backend.set_default_output(HEADSET);
    follow_default(&mut backend);
    all_show(&mut backend);
    near(gain_db(&backend, DESK), others);
}

// covers: S496
#[test]
fn what_the_user_puts_back_between_a_stop_and_a_start_reaches_the_stand_in() {
    let mut wrong = Vec::new();
    for (mute, untagged) in [(false, true), (true, true), (false, false), (true, false)] {
        let case = format!("mute {mute}, untagged {untagged}");
        let mut backend = backend(untagged);
        let _fakes = with_stand_in(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        let others = gain_db(&backend, DESK);
        // Both moves arrive as one, with the stop between them.
        if mute {
            backend.mute_master(true);
            backend.stop();
            backend.mute_output(SPEAKERS, false);
        } else {
            backend.set_master_volume(30.0);
            backend.stop();
            backend.set_output_level(SPEAKERS, 0.7);
        }
        backend.start(&SourceId::WholeSystem).unwrap();
        // Until its half second is over, the write may still be on its way.
        backend.hold_ui_loop(LATE_WRITE);
        backend.follow_volumes();
        let (level, muted) = volume(&mut backend, CABLE);
        let written = if mute { 0.7 } else { 0.3 };
        if (level - written).abs() > 0.01 || muted != mute {
            wrong.push(format!("{case}: too early at {level:.2}, muted {muted}"));
        }
        backend.hold_ui_loop(Duration::from_millis(1));
        backend.follow_volumes();
        for id in [SPEAKERS, CABLE] {
            let (level, muted) = volume(&mut backend, id);
            if (level - 0.7).abs() > 0.01 || muted {
                wrong.push(format!("{case}: {id} at {level:.2}, muted {muted}"));
            }
        }
        let now = gain_db(&backend, DESK);
        if (now - others).abs() > 0.1 {
            wrong.push(format!("{case}: the desk {now:.2} dB, not {others:.2}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// covers: S496
#[test]
fn a_write_that_shows_after_its_half_second_counts_after_all() {
    type Act = fn(&mut MockBackend);
    let nothing: Act = |_| {};
    let mute: Act = |backend| backend.mute_master(true);
    let unmute: Act = |backend| backend.mute_master(false);
    let lower: Act = |backend| backend.set_master_volume(30.0);
    let ends = |untagged: bool, before: Act, act: Act, stops: bool, late: bool| {
        let mut backend = backend(untagged);
        let _fakes = with_stand_in(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        before(&mut backend);
        backend.hold_ui_loop(LATE_WRITE * 2);
        backend.follow_volumes();
        if late {
            backend.delay_volume_writes();
        }
        act(&mut backend);
        if stops {
            backend.stop();
            backend.start(&SourceId::WholeSystem).unwrap();
        }
        stand_in_shows(&mut backend);
        backend.hold_ui_loop(LATE_WRITE * 2);
        backend.follow_volumes();
        stand_in_shows(&mut backend);
        all_show(&mut backend);
        (
            volume(&mut backend, SPEAKERS),
            volume(&mut backend, CABLE),
            gain_db(&backend, DESK),
        )
    };
    let mut wrong = Vec::new();
    for (name, before, act) in [
        ("a mute", nothing, mute),
        ("an unmute", mute, unmute),
        ("0.7 to 0.3", nothing, lower),
    ] {
        for (untagged, stops) in [(false, true), (true, true), (false, false), (true, false)] {
            let at_once = ends(untagged, before, act, stops, false);
            let late = ends(untagged, before, act, stops, true);
            let near = |a: f64, b: f64| a == b || (a - b).abs() < 0.1;
            let same = |a: (f32, bool), b: (f32, bool)| (a.0 - b.0).abs() < 0.01 && a.1 == b.1;
            if !same(late.0, at_once.0) || !same(late.1, at_once.1) || !near(late.2, at_once.2) {
                wrong.push(format!(
                    "{name}, untagged {untagged}, stops {stops}: {late:?}, not {at_once:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// covers: S496, S506
#[test]
fn a_mute_the_last_jack_took_mutes_no_other_jack() {
    let mut backend = backend(false);
    let _fakes = with_stand_in(&mut backend);
    plug(&mut backend, JACKS[0]);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.mute_output(CABLE, true);
    backend.follow_volumes();
    assert!(volume(&mut backend, SPEAKERS).1);
    plug(&mut backend, JACKS[1]);
    backend.set_output_level(SPEAKERS, 0.5);
    backend.mute_output(SPEAKERS, false);
    backend.follow_volumes();
    assert_eq!(backend.master_view().silence, MasterSilence::Held);
    assert!(!volume(&mut backend, CABLE).1);
    assert_eq!(gain_of(&backend, DESK), Some(0.0));
}

// covers: S505, S506
#[test]
fn a_silent_computer_starts_at_0_on_an_output_without_a_volume_and_unmutes_to_the_old_level() {
    for silenced in ["at 0", "muted", "held"] {
        for restarts in [None, Some(false), Some(true)] {
            let mut backend = backend(false);
            backend.connect_output(HEADSET, "Headset");
            backend.connect_output("bare", "Bare");
            backend.hide_output_volume("bare");
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            let heard = gain_db(&backend, DESK);
            silence(&mut backend, SPEAKERS, silenced != "at 0");
            if silenced == "held" {
                backend.set_default_output(HEADSET);
                follow_default(&mut backend);
                assert_eq!(backend.master_view().silence, MasterSilence::Held);
            }
            backend.set_default_output("bare");
            follow_default(&mut backend);
            // With the unmute before the next start, or after it.
            if let Some(unmutes) = restarts {
                backend.stop();
                if unmutes {
                    backend.mute_master(false);
                }
                backend.start(&SourceId::WholeSystem).unwrap();
                backend.poll();
            }
            let case = format!("{silenced}, restarts {restarts:?}");
            if restarts == Some(true) {
                near(gain_db(&backend, DESK), heard);
                continue;
            }
            assert_eq!(backend.master_volume(), 0.0, "{case}");
            assert_eq!(backend.master_view().silence, MasterSilence::Held, "{case}");
            assert_eq!(gain_of(&backend, DESK), Some(0.0), "{case}");
            backend.mute_master(false);
            near(gain_db(&backend, DESK), heard);
            assert_eq!(backend.master_view().silence, MasterSilence::None, "{case}");
        }
    }
}

// covers: S505, S506
#[test]
fn a_computer_at_0_starts_the_master_at_0_on_an_output_without_a_volume() {
    for stand_in in [true, false] {
        for streams in [true, false] {
            let mut backend = backend(false);
            backend.connect_output(HEADSET, "Headset");
            backend.hide_output_volume(HEADSET);
            let fakes = stand_in.then(|| with_stand_in(&mut backend));
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            if !streams {
                backend.stop();
            }
            let shown = if stand_in && streams { CABLE } else { SPEAKERS };
            silence(&mut backend, shown, false);
            backend.set_default_output(HEADSET);
            if let Some((fake, _)) = &fakes {
                fake.0.borrow_mut().console = Some(HEADSET.to_owned());
            }
            follow_default(&mut backend);
            if !streams {
                backend.start(&SourceId::WholeSystem).unwrap();
                backend.poll();
            }
            let case = format!("stand-in {stand_in}, streams {streams}");
            assert!(backend.master_volume() < 0.02, "{case}");
            assert_eq!(gain_of(&backend, DESK), Some(0.0), "{case}");
            backend.set_master_volume(2.0);
            near(gain_db(&backend, DESK), row_db(60.0, position_db(2.0)));
        }
    }
}

struct Random(u64);

impl Random {
    fn below(&mut self, end: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % end
    }

    fn coin(&mut self) -> bool {
        self.below(2) == 0
    }

    /// A slider position, 0 one time in eight.
    fn position(&mut self) -> f32 {
        if self.below(8) == 0 {
            0.0
        } else {
            (1 + self.below(100)) as f32 / 100.0
        }
    }
}

const STEP_DB: f64 = 0.25;

/// Half a step near the top of the slider.
const ROUNDED: f32 = 0.006;

/// A session over the mock in random order, with the law's own account of
/// what the other speakers may play at.
struct Walk {
    backend: MockBackend,
    random: Random,
    /// What AudioSync is told only later, apart from the draws above.
    notices: Random,
    untagged: bool,
    /// The default endpoints and the record on disk, with a stand-in.
    fake: Option<Shared<Fake>>,
    store: Option<Shared<Store>>,
    disk: Disk,
    /// The settings file of a launch that couldn't read it yet.
    file: Option<(StoredMaster, f64)>,
    late: bool,
    streams: bool,
    default: &'static str,
    jack: usize,
    /// The volume each jack was left at.
    jacks: [Option<(f32, bool)>; 2],
    /// The default output and jack of the last session's end.
    last: Option<(&'static str, usize)>,
    /// The outputs a session ran on, whose row isn't folded again.
    folded: std::collections::BTreeSet<&'static str>,
    /// The user's last position and mute, from any control.
    wanted: (f32, bool),
    /// The level and mute the user had each output at as another took over (S529).
    beside: BTreeMap<&'static str, (f32, bool)>,
    /// The mute the default output came back with is AudioSync's (S526).
    ours: bool,
    /// The user moved the volume in this launch, at rest too.
    turned: bool,
    /// A session began in this launch.
    ran: bool,
    /// The user moved or unmuted the volume on the output of the settings file
    /// still to be read, which ends the silence it tells of (S506).
    ended: bool,
    /// A jack's volume came right before the jack, which nothing tells
    /// from such a move (S506).
    swapped: bool,
    /// The level of a fold's write that hasn't shown.
    folding: Option<f32>,
    /// The level that fold found, the writes up to it and how long ago it was.
    folded_at: (f32, usize, Duration),
    /// The last fold's level, or the highest the slider was moved to since: a
    /// move from before it may still show, and counts for nothing.
    since_fold: Option<f32>,
    offset: Offset,
    /// A slider the user has held since the last step: the epoch it was taken
    /// at and the offset then, `None` at 0, where no offset counts.
    held: Option<(u32, f64)>,
    /// The others' last gain above position 0, in dB.
    kept: f64,
    /// The others' gains as they played since all last settled.
    heard: Vec<f64>,
    /// Their gain at the last stop, where a fold still had to show.
    had: Option<f64>,
    /// The last default output went muted or at 0, and the user hasn't moved
    /// the volume or unmuted since.
    silent: bool,
    unplugged: bool,
    /// The stand-in's level when the last session took it, which a write of
    /// the one before may not have left yet.
    taken: f32,
    /// What AudioSync wrote before the start, where the user has put the
    /// slider or the mute back since: the stand-in may show it for half a
    /// second (S496).
    put_back: Option<(f32, bool)>,
    /// The highest level of another jack's channel in this step.
    passed: f32,
    /// The level of the default output AudioSync read last.
    read: f32,
    writes: usize,
    steps: Vec<String>,
    /// For the orders from an old master of 0.
    zero: Option<FromZero>,
}

/// The law from an update with the old master at 0 to the user's first volume
/// move or unmute: the default output plays at most at the level its arrival
/// found times its row, and every other speaker is silent (S502, S506).
#[derive(Default)]
struct FromZero {
    /// The other possible default outputs play in AudioSync too.
    on: bool,
    moved: bool,
    /// That level of each default output and jack, in dB.
    tops: BTreeMap<(&'static str, usize), f64>,
    last_default: &'static str,
    /// The mock's output starts looked at so far.
    starts: usize,
    looked_at: Duration,
    /// The default output as AudioSync was killed with its write to it, of a
    /// level above 0, still on its way.
    killed_over: Option<&'static str>,
    over: BTreeMap<Cause, Over>,
}

/// Why a speaker plays above the law.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Cause {
    /// The write to the default output is on its way (S502).
    DefaultBeforeItsWriteShows,
    /// The default output changed while the write to the last one was.
    LastDefaultBeforeItsWriteShows,
    /// AudioSync was killed while its write of a level above 0 to the default
    /// output was on its way: the next launch takes the device's rounding for
    /// the user's move.
    AnotherSpeakerAfterAKillBeforeTheWriteShows,
    DefaultWithEveryWriteShown,
    AnotherSpeaker,
}

impl Cause {
    fn is_red(self) -> bool {
        matches!(
            self,
            Self::DefaultWithEveryWriteShown | Self::AnotherSpeaker
        )
    }
}

struct Over {
    /// The first speaker heard so, after how many steps.
    first: (String, usize),
    /// In dB above the law, or of another speaker.
    most: f64,
    lasted: Duration,
    now: bool,
}

const JACKS: [u32; 2] = [form_factor::SPEAKERS, form_factor::HEADPHONES];

impl Walk {
    fn new(seed: u64) -> Walk {
        Walk::updated_from(50.0, seed, None)
    }

    /// The same draws after an update with the old master at 0, on the system
    /// asked for: `untagged` is Linux.
    fn from_zero(seed: u64, untagged: bool) -> Walk {
        let mut walk = Walk::updated_from(0.0, seed, Some(untagged));
        let on = walk.notices.coin();
        walk.steps[0].push_str(&format!(", the headset and the third on {on}"));
        walk.zero = Some(FromZero {
            on,
            ..FromZero::default()
        });
        walk.switches_on();
        walk
    }

    fn updated_from(master: f64, seed: u64, system: Option<bool>) -> Walk {
        let mut random = Random(seed);
        let (untagged, late, mirrored) = (random.coin(), random.coin(), random.coin());
        let untagged = system.unwrap_or(untagged);
        let mut backend = updated(master);
        backend.read_decibels(untagged);
        for id in [SPEAKERS, HEADSET, THIRD] {
            backend.round_volume_writes(id, STEP_DB);
        }
        plug(&mut backend, JACKS[0]);
        if untagged {
            backend.split_channels(SPEAKERS, &[0.343, 0.1]);
        }
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.8);
        backend.connect_output(THIRD, "Third");
        backend.set_output_level(THIRD, 0.2);
        backend.set_output_level(SPEAKERS, 0.7);
        backend.set_default_output(SPEAKERS);
        backend.list_outputs().unwrap();
        let (fake, store) = mirrored.then(|| with_stand_in(&mut backend)).unzip();
        if let Some(fake) = &fake {
            let mut fake = fake.0.borrow_mut();
            let mut third = fake.endpoints[1].clone();
            third.id = THIRD.to_owned();
            fake.endpoints.push(third);
        }
        let disk = save_folds_on(&mut backend);
        if late {
            backend.delay_volume_writes();
        }
        Walk {
            writes: backend.volume_record().writes().len(),
            backend,
            random,
            notices: Random(!seed),
            untagged,
            fake,
            store,
            disk,
            file: None,
            late,
            streams: false,
            default: SPEAKERS,
            jack: 0,
            jacks: [None; 2],
            last: None,
            folded: std::collections::BTreeSet::new(),
            wanted: (0.7, false),
            beside: BTreeMap::from([(SPEAKERS, (0.7, false))]),
            ours: false,
            turned: false,
            ran: false,
            ended: false,
            swapped: false,
            folding: None,
            folded_at: (0.0, 0, Duration::ZERO),
            since_fold: None,
            offset: Offset::default(),
            held: None,
            kept: position_db(master),
            heard: vec![position_db(master)],
            had: None,
            silent: false,
            unplugged: false,
            taken: 0.33,
            put_back: None,
            passed: 0.0,
            read: 0.7,
            steps: vec![format!(
                "untagged {untagged}, late {late}, stand-in {mirrored}"
            )],
            zero: None,
        }
    }

    /// The other possible default outputs play in AudioSync too.
    fn switches_on(&mut self) {
        if self.zero.as_ref().is_some_and(|zero| zero.on) {
            for id in [HEADSET, THIRD] {
                self.backend.set_output_enabled(id, true).unwrap();
            }
        }
    }

    /// The user moved the volume or unmuted.
    fn touched(&mut self) {
        if let Some(zero) = &mut self.zero {
            zero.moved = true;
        }
    }

    fn untouched(&self) -> bool {
        self.zero.as_ref().is_some_and(|zero| !zero.moved)
    }

    /// An arrival found the default output at `position` with its row at
    /// `row`. What AudioSync wrote there before counts too, but a jack that
    /// came has a level of the system's.
    fn finds(&mut self, position: f32, row: f64, jack: bool) {
        let place = self.place();
        if let Some(zero) = &mut self.zero {
            let top = position_db(f64::from(position) * 100.0) + position_db(row);
            let last = zero.tops.get(&place).filter(|_| !jack);
            let top = last.map_or(top, |last| last.min(top));
            zero.tops.insert(place, top);
        }
    }

    /// Looks at every speaker while the user hasn't touched the volume.
    fn listens(&mut self) {
        let place = self.place();
        let now = self.backend.driver().awake_clock();
        let starts = self.backend.driver().start_gains().to_vec();
        let Some(mut zero) = self.zero.take() else {
            return;
        };
        let mut heard: Vec<(String, f64)> = Vec::new();
        for id in [SPEAKERS, HEADSET, THIRD, DESK] {
            heard.push((id.to_owned(), stream_db(&mut self.backend, id)));
        }
        let network = position_db(self.backend.policy.master());
        heard.push(("a network speaker".to_owned(), network));
        // What each stream began at.
        for (id, gain) in starts.iter().skip(zero.starts) {
            if id != self.default {
                heard.push((id.clone(), 20.0 * f64::from(*gain).log10()));
            }
        }
        zero.starts = starts.len();
        let passed = now.saturating_sub(zero.looked_at);
        zero.looked_at = now;
        for over in zero.over.values_mut().filter(|over| over.now) {
            over.lasted += passed;
            over.now = false;
        }
        for (id, db) in heard {
            let is_default = id == self.default;
            let top = zero.tops.get(&place).filter(|_| is_default);
            let top = top.map_or(f64::NEG_INFINITY, |top| top + STEP_DB);
            // An output nothing is played on reads at its lowest.
            if db <= top || db < -100.0 {
                continue;
            }
            let on_its_way = self.backend.waits_to_show(&id);
            let cause = match (is_default, on_its_way) {
                (true, true) => Cause::DefaultBeforeItsWriteShows,
                (true, false) => Cause::DefaultWithEveryWriteShown,
                (false, true) if id == zero.last_default => Cause::LastDefaultBeforeItsWriteShows,
                (false, _) if zero.killed_over == Some(self.default) => {
                    Cause::AnotherSpeakerAfterAKillBeforeTheWriteShows
                }
                (false, _) => Cause::AnotherSpeaker,
            };
            let above = if is_default { db - top } else { db };
            let over = zero.over.entry(cause).or_insert_with(|| Over {
                first: (id, self.steps.len()),
                most: above,
                lasted: Duration::ZERO,
                now: true,
            });
            over.most = over.most.max(above);
            over.now = true;
        }
        zero.last_default = self.default;
        self.zero = Some(zero);
    }

    /// `to`, or near it, where no write of AudioSync's that a device may have
    /// rounded reads the same: within half a second of one nothing tells them
    /// apart (S496).
    fn apart(&self, id: &str, mut to: f32) -> f32 {
        let writes = self.backend.volume_record().writes();
        let own = writes.iter().rev().filter_map(|write| match write {
            VolumeWrite::Level { id: on, level } if on == id && *level > 0.0 => Some(*level),
            _ => None,
        });
        let own: Vec<f32> = own.take(4).collect();
        while to > 0.0 && own.iter().any(|own| (own - to).abs() < 0.03) {
            to = (to + 0.07) % 1.0;
        }
        to
    }

    /// The output whose slider the system shows.
    fn shown(&self) -> &'static str {
        let mirrors = |fake: &Shared<Fake>| fake.0.borrow().console.as_deref() == Some(CABLE);
        if self.fake.as_ref().is_some_and(mirrors) {
            CABLE
        } else {
            self.default
        }
    }

    /// The others' gain in dB by the law, for what the default output reads.
    fn law(&mut self, muted: bool) -> f64 {
        let position = level(&mut self.backend, self.default);
        self.law_at(position, muted)
    }

    fn law_at(&self, position: f64, muted: bool) -> f64 {
        let gains = Master {
            model: MasterModel::SystemVolume,
            level: Level {
                position,
                db: position_db(position * 100.0),
            },
            offset: self.offset,
            muted,
            held: false,
        }
        .gains();
        20.0 * gains.others.log10()
    }

    fn step(&mut self) {
        let (left, mut before) = (self.default, volume(&mut self.backend, self.default));
        // The level the output an arrival finds has, and another jack's.
        let (mut arrived, mut found, mut jack) = (false, 0.0, None);
        let mut takes_the_last = false;
        self.passed = 0.0;
        let rows = [SPEAKERS, HEADSET, THIRD];
        let rows = rows.map(|id| {
            // One AudioSync never played on has no row of its own (S502).
            let has = self.backend.policy.has_settings(id);
            let row = has.then(|| self.backend.policy.settings(id).volume);
            (id, row.unwrap_or(100.0))
        });
        self.disk.lock().unwrap().take();
        match self.random.below(17) {
            0 | 1 if !self.streams => {
                self.steps.push("start".to_owned());
                // The user's last move hasn't shown as the session starts.
                let waits = self.late && self.random.coin();
                if self.folding.is_none() {
                    if !waits {
                        self.lands_first(self.default);
                        self.backend.follow_volumes();
                    }
                    let asked = (self.backend.master_volume() / 100.0) as f32;
                    let mutes = self.backend.master_view().silence == MasterSilence::Muted;
                    let reads = volume(&mut self.backend, self.default);
                    let apart = (asked - reads.0).abs() > 0.005 || mutes && !reads.1;
                    self.put_back = apart.then_some((asked, mutes));
                }
                found = level(&mut self.backend, self.default) as f32;
                takes_the_last = waits && self.folds(found);
                self.taken = level(&mut self.backend, CABLE) as f32;
                let saved = self.backend.stored_master().map(|stored| stored.position);
                self.backend.start(&SourceId::WholeSystem).unwrap();
                (self.streams, self.ran) = (true, true);
                arrived = self.last != Some(self.place());
                // A move at rest on the last session's output ends the wait
                // there, muted or not (S506).
                let moved = |saved: f64| (saved - f64::from(found)).abs() > 1e-4;
                if !arrived && found > 0.0 && saved.is_some_and(moved) {
                    self.silent = false;
                }
                // Turned down while nothing played, the others follow, waiting or not.
                if !arrived && found > 0.0 && !waits && self.folding.is_none() {
                    self.kept = self.kept.min(self.law_at(f64::from(found), false));
                }
            }
            0 => {
                let untold = self.notices.coin();
                let dragged = !untold && self.late && self.notices.coin();
                let mut from = self.wanted.0;
                if untold {
                    self.moves_untold((left, before));
                } else if dragged {
                    from = self.drags((left, before));
                }
                self.steps.push("stop".to_owned());
                // The user's last move counts, though it hasn't shown (S506),
                // nor the fold before it (S502).
                let shown = level(&mut self.backend, self.default) as f32;
                let asked = self.wanted.0;
                let at = |level: f32| (asked - level).abs() <= ROUNDED;
                let late = self.late && !at(shown);
                let held = self.backend.master_view().silence == MasterSilence::Held;
                let untouched = |fold: f32| at(fold) || at(self.folded_at.0);
                let folds = self.folding.is_some_and(untouched);
                let counts = asked > 0.0 && !(held && !untold || self.silent || folds);
                let left_on = self.shown();
                self.backend.stop();
                // On the same output the others keep their level until the fold
                // shows (S502).
                self.had = self.folding.map(|_| self.kept);
                if (late || untold || dragged) && counts {
                    let asked = self.law_at(f64::from(asked), false);
                    // A raise that hasn't shown is none the others had. Under
                    // a stand-in the output was read before the stop.
                    let direct = left_on == self.default;
                    let read = [if direct { shown } else { self.read }, shown];
                    let [read, now] = read.map(|level| match level > 0.0 {
                        _ if !late => asked,
                        true => self.law_at(f64::from(level), false).min(asked),
                        false => self.kept.min(asked),
                    });
                    self.kept = read.max(now);
                    self.rounds_kept(read.min(now));
                    self.heard = vec![self.kept];
                } else if self.late && asked == 0.0 {
                    // The last level above 0 is the one Master was at, which
                    // may not have shown.
                    self.rounds_kept(self.kept.min(self.law_at(f64::from(from), false)));
                }
                self.backend.hold_volume_notifications(false);
                self.streams = false;
                self.last = Some(self.place());
            }
            1 | 2 => {
                let to = self.random.position();
                self.steps.push(format!("the master to {to}"));
                self.moves_on(to);
                self.backend.set_master_volume(f64::from(to) * 100.0);
                self.moves((to, false));
            }
            3 | 4 => {
                let (id, to) = (self.shown(), self.random.position());
                let to = self.apart(id, to);
                self.steps.push(format!("the system's slider to {to}"));
                self.lands_first(id);
                self.moves_on(to);
                let was = volume(&mut self.backend, id);
                self.backend.set_output_level(id, to);
                self.slides(was, id);
            }
            5 => {
                let (id, muted) = (self.shown(), self.random.coin());
                self.steps.push(format!("the system's mute {muted}"));
                self.lands_first(id);
                let (at, was) = volume(&mut self.backend, id);
                self.mutes(at, muted);
                self.backend.mute_output(id, muted);
                self.silent &= muted || !was;
                if was && !muted {
                    self.touched();
                    self.sounds(at);
                }
            }
            6 => {
                let muted = self.random.coin();
                self.steps.push(format!("the master's mute {muted}"));
                let at = self.backend.master_volume();
                let was = self.backend.master_view().silence == MasterSilence::Muted;
                self.backend.mute_master(muted);
                let now = self.backend.master_volume();
                self.mutes((now / 100.0) as f32, muted);
                if now != at {
                    // Unmuting at 0 gives the last level back (S493).
                    self.wanted.0 = (now / 100.0) as f32;
                    self.turned = true;
                }
                self.silent &= now == at && (muted || !was);
                if was && !muted {
                    self.sounds((now / 100.0) as f32);
                }
                if !muted {
                    self.touched();
                }
            }
            7 if self.default == SPEAKERS => {
                let (mut to, mut muted) = (self.random.position(), self.random.coin());
                let mut channel = self.random.coin().then(|| self.random.position());
                // When the jack comes: before a channel's level, the whole
                // level or the mute, after them all, or along with them.
                let order = self.random.below(5);
                self.steps.push(format!(
                    "another jack at {channel:?}, then {to}, muted {muted}, order {order}"
                ));
                self.lands();
                self.written((left, before), None);
                // The others' gain by the law, and at least.
                let (was, muted_before) = volume(&mut self.backend, SPEAKERS);
                self.keeps_last_heard();
                let mut gains = [self.kept, self.kept];
                let mut unsure = false;
                if !self.late && self.random.coin() {
                    let silent = self.silent || muted_before || was == 0.0;
                    let own = self.moves_the_master();
                    unsure = silent && !own;
                    gains = if own {
                        [self.kept; 2]
                    } else {
                        [gains[0].min(self.kept), self.kept]
                    };
                }
                before = volume(&mut self.backend, SPEAKERS);
                self.leaves();
                // At a level just left no change says that its volume came.
                let now = before.0;
                let near = |to: f32, at: f32| (at - to).abs() < 0.03;
                self.jacks[self.jack] = Some(before);
                // The system keeps each jack's volume. A new one for the jack
                // the last session ended on would be the user's move.
                let own = self.jacks[1 - self.jack].filter(|_| !self.streams);
                if let Some(own) = own {
                    (to, muted) = own;
                }
                while own.is_none() && (near(to, was) || near(to, now)) {
                    to = (to + 0.07) % 1.0;
                }
                while channel.is_some_and(|at| near(at, was) || near(at, now) || near(at, to)) {
                    channel = channel.map(|at| (at + 0.07) % 1.0);
                }
                // Neither a level of 0 on the new jack nor the user's move
                // right before it can be told from the other (S506).
                unsure |= channel.is_some_and(|at| at < 0.005);
                self.passed = channel.unwrap_or(0.0);
                // Before the jack each of its levels may be the user's move.
                let mut least = gains[0];
                let levels = [channel, Some(to)].into_iter().zip(0..);
                for (at, _) in levels.filter(|(_, part)| *part < order) {
                    if let Some(at) = at {
                        least = least.min(self.law_at(f64::from(at), false));
                    }
                }
                self.jack = 1 - self.jack;
                let alone = order < 4;
                for part in 0..4 {
                    if alone {
                        self.backend.follow_volumes();
                    }
                    if part == order % 4 {
                        plug(&mut self.backend, JACKS[self.jack]);
                    }
                    if alone {
                        self.backend.follow_volumes();
                    }
                    match (part, channel) {
                        (0, Some(at)) => self.backend.set_output_level(SPEAKERS, at),
                        (1, _) => self.backend.set_output_level(SPEAKERS, to),
                        (2, _) => self.backend.mute_output(SPEAKERS, muted),
                        _ => {}
                    }
                }
                self.backend.follow_volumes();
                if self.streams {
                    let stored = self.backend.stored_master().unwrap();
                    let gain = stored.gain_db.unwrap_or(f64::NEG_INFINITY).min(0.0);
                    let slack = 3.0 * STEP_DB;
                    // Above the anchor they move in bigger steps (S500).
                    let Offset { k_db, anchor_db } = self.offset;
                    let steep = (1.0 + k_db.min(0.0) / anchor_db.min(-1.0)).max(1.0);
                    // Before a raise that hasn't shown they may be quieter.
                    assert!(
                        self.zero.is_some()
                            || gain <= gains[0] + slack
                                && (self.late || gain >= least - slack * steep),
                        "the others keep {gain} dB where the law gives {least} to {gains:?}"
                    );
                    // Which came first may not show, and then the quieter counts.
                    self.kept = gain;
                    self.silent |= unsure && stored.silent;
                } else {
                    // A channel at 0 may leave them silent (S506's last limit).
                    let stored = self.backend.stored_master();
                    self.silent |= stored.is_some_and(|stored| stored.silent);
                }
                // Over the stand-in the output's own level is no move (S496).
                let first = (2..4).contains(&order) || order == 1 && channel.is_some();
                self.swapped |= first && self.shown() != CABLE;
                // A write sent to the old jack that lands on this one is a
                // move of the master, after the arrival.
                let came = volume(&mut self.backend, SPEAKERS);
                jack = Some(came.0);
                self.land_writes();
                self.backend.follow_volumes();
                if came != volume(&mut self.backend, SPEAKERS) {
                    self.silent = false;
                    self.touched();
                }
                self.backend.hold_ui_loop(LATE_WRITE * 2);
                arrived = self.streams;
                self.wanted = volume(&mut self.backend, SPEAKERS);
            }
            8 => {
                self.steps.push("the other default output".to_owned());
                self.lands();
                self.written((left, before), None);
                before = volume(&mut self.backend, left);
                self.beside.insert(left, (before.0, before.1 && !self.ours));
                self.leaves();
                let leaves_stand_in = self.streams && self.shown() == CABLE;
                self.default = if self.default == SPEAKERS {
                    if self.random.coin() {
                        self.steps.push("the speakers are unplugged".to_owned());
                        self.unplugged = true;
                        self.backend.disconnect_output(SPEAKERS);
                    }
                    if self.notices.coin() { HEADSET } else { THIRD }
                } else {
                    if self.unplugged {
                        self.plug_in();
                    }
                    SPEAKERS
                };
                self.backend.set_default_output(self.default);
                if let Some(fake) = &self.fake {
                    let mut fake = fake.0.borrow_mut();
                    fake.console = Some(self.default.to_owned());
                    fake.multimedia = Some(self.default.to_owned());
                }
                self.wanted = volume(&mut self.backend, self.default);
                found = self.wanted.0;
                if leaves_stand_in && self.notices.coin() {
                    self.stand_in_tells();
                    // Back beside the last default, the speakers go down first (S525).
                    self.backend.apply_late_writes_to(self.default);
                    self.wanted = volume(&mut self.backend, self.default);
                    found = self.wanted.0;
                }
                let unmuted = |beside: &(f32, bool)| !beside.1;
                self.ours = self.wanted.1 && self.beside.get(self.default).is_some_and(unmuted);
                follow_default(&mut self.backend);
                arrived = self.streams;
            }
            9 | 10 => {
                let span = Duration::from_millis(self.random.below(800));
                self.steps.push(format!("{span:?} pass"));
                // A write later than that counts as never shown, but for the
                // fold and those before it while nothing followed (S502).
                let (_, writes, age) = &mut self.folded_at;
                *age += span;
                let slow = *writes == self.writes && *age < Duration::from_secs(4);
                let slow = slow && self.folding.is_some() && self.random.coin();
                let shows = |age: Duration| !slow && age + span >= LATE_WRITE;
                while self.backend.oldest_late_write().is_some_and(shows) {
                    self.backend.apply_late_write();
                    self.fold_lands();
                    self.backend.follow_volumes();
                }
                self.backend.follow_volumes();
                self.backend.hold_ui_loop(span);
            }
            11 if self.streams && self.default == SPEAKERS && self.shown() == CABLE => {
                self.unplugs_under_the_stand_in();
                self.wanted = volume(&mut self.backend, SPEAKERS);
                found = self.wanted.0;
                follow_default(&mut self.backend);
                arrived = true;
            }
            12 if self.streams => self.refuses_writes(),
            14 if self.streams && self.file.is_some() => {
                arrived = self.reads_the_file();
                found = level(&mut self.backend, self.default) as f32;
                follow_default(&mut self.backend);
            }
            13 => {
                self.lands();
                self.is_killed(None);
            }
            _ => {
                self.steps.push("a late write shows".to_owned());
                self.backend.apply_late_write();
            }
        }
        self.backend.follow_volumes();
        if self.random.coin() {
            self.backend.poll();
        }
        // An output the system won't give up keeps its row for a later stream
        // to fold (S470, S502).
        let kept = self.fake.is_some() && self.shown() != CABLE;
        let first = arrived && !kept && self.folded.insert(self.default);
        let mut fold = self.written((left, before), first.then_some(found));
        // One just set that is quieter and doesn't show yet is what the fold takes (S502).
        if first && takes_the_last && fold.is_none() && self.wanted.0 < found {
            fold = Some(self.wanted.0);
            self.folding = fold;
            self.folded_at = (found, self.writes, Duration::ZERO);
        }
        if arrived {
            let row = rows.iter().find(|row| row.0 == self.default).unwrap().1;
            self.finds(jack.unwrap_or(found), row, jack.is_some());
            self.had = None;
            self.since_fold = fold;
            // The fold takes the place of a move right before it.
            if let Some(fold) = fold {
                self.wanted.0 = fold;
            }
            self.arrives(fold.or(jack));
        }
        self.check();
        let saved = self.disk.lock().unwrap().take();
        if saved.is_some() && self.random.coin() {
            self.is_killed(saved);
        }
    }

    /// AudioSync is killed, with the fold's save or all of it on disk, and
    /// starts again.
    fn is_killed(&mut self, saved: Option<(StoredMaster, f64)>) {
        // The balance of channels all at 0 is nowhere but in AudioSync.
        let at_zero = !self.unplugged && level(&mut self.backend, SPEAKERS) == 0.0;
        if self.unplugged || at_zero && !self.untouched() {
            return;
        }
        self.steps.push("AudioSync is killed".to_owned());
        let whole = |file: &StoredMaster| file.output.is_some() && file.gain_db.is_some();
        let file = self.backend.stored_master().filter(whole);
        self.file = file.map(|file| (file, self.backend.in_app_master()));
        let above_0 = saved
            .as_ref()
            .is_some_and(|(saved, _)| saved.position > 0.0);
        let on_its_way = above_0 && self.backend.waits_to_show(self.default);
        let mut backend = relaunched(&mut self.backend, self.default, saved);
        backend.read_decibels(self.untagged);
        for id in [SPEAKERS, HEADSET, THIRD] {
            backend.round_volume_writes(id, STEP_DB);
        }
        let (third, muted) = volume(&mut self.backend, THIRD);
        backend.connect_output(THIRD, "Third");
        backend.set_output_level(THIRD, third);
        backend.mute_output(THIRD, muted);
        backend.set_default_output(self.default);
        plug(&mut backend, JACKS[self.jack]);
        // At 0 the output goes on as one with a single volume.
        if let Some(channels) = self.backend.channels(SPEAKERS).filter(|_| !at_zero) {
            backend.split_channels(SPEAKERS, &channels);
        }
        if let Some(zero) = &mut self.zero {
            zero.starts = 0;
            zero.looked_at = Duration::ZERO;
            zero.killed_over = on_its_way.then_some(self.default);
        }
        if let (Some(fake), Some(store)) = (&self.fake, &self.store) {
            backend.set_default_switch(Box::new(fake.clone()), Box::new(store.clone()));
        }
        backend.list_outputs().unwrap();
        self.disk = save_folds_on(&mut backend);
        if self.late {
            backend.delay_volume_writes();
        }
        self.backend = backend;
        self.switches_on();
        self.writes = self.backend.volume_record().writes().len();
        if self.streams {
            self.last = Some(self.place());
        }
        self.streams = false;
        self.turned = false;
        self.ran = false;
        self.ended = false;
        self.swapped = false;
        self.folding = None;
        self.since_fold = None;
        self.held = None;
        self.wanted = volume(&mut self.backend, self.default);
        self.note();
    }

    /// The user moves the volume right before something else. Returns whether
    /// AudioSync wrote it to the default output.
    fn moves_the_master(&mut self) -> bool {
        let (mut to, id) = (self.random.position(), self.shown());
        let system = self.random.coin();
        if system {
            to = self.apart(id, to);
        }
        self.steps
            .push(format!("to {to} right before, in the system {system}"));
        if system {
            let was = volume(&mut self.backend, id);
            self.backend.set_output_level(id, to);
            self.slides(was, id);
        } else {
            self.backend.set_master_volume(f64::from(to) * 100.0);
            let now = volume(&mut self.backend, id);
            self.moves(now);
        }
        self.backend.follow_volumes();
        self.check();
        self.writes = self.backend.volume_record().writes().len();
        !system || id == CABLE
    }

    /// The user moves the slider of output `id` from `was`. Back where it
    /// was, nothing shows that anyone touched it.
    fn slides(&mut self, was: (f32, bool), id: &str) {
        let now = volume(&mut self.backend, id);
        if now == was {
            self.wanted = now;
        } else {
            self.moves(now);
        }
    }

    /// The user has the volume at `to` now, and the others play again.
    fn moves(&mut self, to: (f32, bool)) {
        self.wanted = to;
        self.silent = false;
        self.turned = true;
        self.touched();
        if !to.1 {
            self.sounds(to.0);
        }
    }

    /// The user's move or unmute left the volume unmuted at `at`.
    fn sounds(&mut self, at: f32) {
        self.turned = true;
        let of_file =
            |(file, _): &(StoredMaster, f64)| file.output.as_deref() == Some(self.default);
        self.ended |= at > 0.0 && self.file.as_ref().is_some_and(of_file);
    }

    /// The user mutes or unmutes at level `at`, which the slider doesn't show
    /// while a fold is still to come.
    fn mutes(&mut self, at: f32, muted: bool) {
        if self.folding.is_none() {
            self.wanted.0 = at;
        }
        self.wanted.1 = muted;
    }

    /// The settings file of the last launch can be read only now. Returns
    /// whether the default output counts as another one than the file's.
    fn reads_the_file(&mut self) -> bool {
        self.steps.push("the settings file is read late".to_owned());
        self.lands();
        // Its offset is the user's own, whatever this launch began with.
        self.held = None;
        let (file, in_app) = self.file.take().unwrap();
        let port = self.backend.stored_master().and_then(|stored| stored.port);
        let another_port = file.port.is_some() && port.is_some() && file.port != port;
        // One kept while a gain was the master arrives as another's (S505, S506).
        let another =
            file.output.as_deref() != Some(self.default) || another_port || !file.system_volume;
        let folded = |id: &&str| file.folded.contains(*id);
        let outputs = [SPEAKERS, HEADSET, THIRD];
        self.folded = outputs.into_iter().filter(folded).collect();
        let saved = file.saved();
        let (kept, offset) = (self.kept, self.offset);
        self.kept = saved.gain_db.min(0.0);
        let position = level(&mut self.backend, self.default);
        self.backend.set_stored_master(Some(file));
        let moved = std::mem::take(&mut self.turned) && self.ran;
        let turned = moved || std::mem::take(&mut self.swapped) && self.ran;
        // The user's own move on its output ended the silence it tells of.
        let waits = another || (saved.position - position).abs() <= 1e-4;
        let waits = saved.silent && waits && !moved && !std::mem::take(&mut self.ended);
        self.silent |= waits;
        if turned {
            // It raises nobody over the user's moves since the launch (S212).
            self.kept = self.kept.min(kept);
        }
        if !another {
            // What each gives here, past full level too (S500).
            let at = |Offset { k_db, anchor_db }: Offset| {
                let db = if position > 0.0 {
                    position_db(position * 100.0)
                } else {
                    0.0
                };
                if position > 0.0 && k_db < 0.0 && anchor_db < 0.0 && db > anchor_db {
                    (anchor_db + k_db) * db / anchor_db
                } else {
                    db + k_db
                }
            };
            // As loud under both but for rounding, the file's own line stays.
            self.offset = if turned && at(offset) < at(saved.offset) - 1e-3 {
                offset
            } else {
                saved.offset
            };
            if position > 0.0 && !waits {
                self.kept = self.law(false);
            }
        }
        self.heard = vec![self.kept];
        self.wanted = volume(&mut self.backend, self.default);
        self.backend.restore_in_app_master(in_app);
        another
    }

    /// The default has left the stand-in, which is back at its own level and
    /// says so within half a second, before AudioSync's next look (S497).
    fn stand_in_tells(&mut self) {
        let later = Duration::from_millis(self.notices.below(501));
        self.steps
            .push(format!("the stand-in tells its own level {later:?} later"));
        self.backend.follow_outputs();
        self.backend.apply_late_writes_to(CABLE);
        self.backend.hold_ui_loop(later);
        let own = level(&mut self.backend, CABLE) as f32;
        self.backend.set_output_level(CABLE, own);
        self.backend.follow_volumes();
    }

    /// The default output is about to go, or its jack to change.
    fn leaves(&mut self) {
        self.since_fold = None;
        let (position, muted) = volume(&mut self.backend, self.default);
        if (muted || position == 0.0) && (self.streams || self.last.is_some()) {
            self.silent = true;
            self.ended = false;
        }
    }

    /// The speakers come back, at the volume they had, and at times unmuted.
    fn plug_in(&mut self) {
        self.unplugged = false;
        self.backend
            .connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
        plug(&mut self.backend, JACKS[self.jack]);
        let unmuted = self.random.coin();
        self.steps
            .push(format!("the speakers are back, unmuted {unmuted}"));
        if unmuted {
            self.backend.mute_output(SPEAKERS, false);
            let beside = self.beside.entry(SPEAKERS);
            beside.and_modify(|beside| beside.1 = false);
        }
    }

    /// The speakers go while the stand-in is the default output, which the
    /// user may move meanwhile, and come back.
    fn unplugs_under_the_stand_in(&mut self) {
        self.steps
            .push("the speakers are unplugged under the stand-in".to_owned());
        self.lands();
        self.leaves();
        self.folding = None;
        let chosen = level(&mut self.backend, CABLE);
        self.backend.disconnect_output(SPEAKERS);
        follow_default(&mut self.backend);
        self.land_writes();
        self.backend.hold_ui_loop(LATE_WRITE * 2);
        self.backend.follow_volumes();
        self.check_stand_in();
        self.keeps_last_heard();
        // At the others' gain (S505), and never above 0 from there.
        let gain = master_for_gain(self.kept + 3.0 * STEP_DB) / 100.0;
        let highest = if chosen > 0.0 { chosen.max(gain) } else { 0.0 };
        let now = level(&mut self.backend, CABLE);
        assert!(
            now <= highest + f64::from(ROUNDED),
            "the stand-in went from {chosen} to {now}"
        );
        self.writes = self.backend.volume_record().writes().len();
        if self.random.coin() {
            let (to, muted) = (self.random.position(), self.random.coin());
            self.steps
                .push(format!("the system's slider to {to}, then muted {muted}"));
            self.backend.set_output_level(CABLE, to);
            self.backend.follow_volumes();
            self.backend.mute_output(CABLE, muted);
            self.backend.follow_volumes();
            self.moves((self.wanted.0, muted));
            self.check_stand_in();
            self.silent = muted || to == 0.0;
            if to > 0.0 {
                self.kept = position_db(f64::from(to) * 100.0);
            }
        }
        self.plug_in();
    }

    /// The default output refuses every write for a while: a move of the
    /// stand-in reaches it once it takes them again, and without one the
    /// master doesn't move.
    fn refuses_writes(&mut self) {
        self.lands();
        let found = volume(&mut self.backend, self.default);
        let (mut to, muted) = (self.random.position(), self.random.coin());
        // Where it already stands there is no move.
        if (to - found.0).abs() < 0.03 {
            to = (to + 0.07) % 1.0;
        }
        self.steps.push(format!(
            "the default output refuses the master at {to}, then muted {muted}"
        ));
        self.backend.refuse_volume_writes_to(self.default, true);
        self.backend.set_master_volume(f64::from(to) * 100.0);
        self.backend.follow_volumes();
        self.backend.mute_master(muted);
        self.backend.follow_volumes();
        self.land_writes();
        assert_eq!(volume(&mut self.backend, self.default), found);
        let master = (self.backend.master_volume() / 100.0) as f32;
        if self.shown() == CABLE {
            self.moves((master, muted));
            // The others follow the level it still has, which is 0 here.
            let silent = muted || master == 0.0 || found.0 == 0.0;
            let others = gain_of(&self.backend, DESK) == Some(0.0);
            // They may follow the mute it still has too.
            assert!(others == silent || others && found.1);
        } else {
            assert!((master - found.0).abs() < ROUNDED, "moved to {master}");
            self.wanted = found;
        }
        self.writes = self.backend.volume_record().writes().len();
        self.backend.refuse_volume_writes_to(self.default, false);
        follow_default(&mut self.backend);
        self.lands();
        let now = volume(&mut self.backend, self.default);
        let takes = (now.0 - self.wanted.0).abs() < ROUNDED && now.1 == self.wanted.1;
        assert!(takes, "the default output is at {now:?}");
    }

    /// The stand-in's slider is a gain on every speaker.
    fn check_stand_in(&mut self) {
        let (position, muted) = volume(&mut self.backend, CABLE);
        let gain = gain_of(&self.backend, DESK).unwrap();
        if self.silent || muted || position == 0.0 {
            assert_eq!(gain, 0.0, "the computer is silent");
            return;
        }
        let others = 20.0 * f64::from(gain).log10() - row_db(60.0, 0.0);
        let law = position_db(f64::from(position) * 100.0);
        assert!(
            others <= law + STEP_DB,
            "the others play at {others} dB where the stand-in gives {law}"
        );
    }

    /// The default output and its jack.
    fn place(&self) -> (&'static str, usize) {
        let jack = if self.default == SPEAKERS {
            self.jack
        } else {
            0
        };
        (self.default, jack)
    }

    /// The writes sent before a move of the user's on output `id`.
    fn lands_first(&mut self, id: &str) {
        self.backend.apply_late_writes_to(id);
        if self.folding.is_some() {
            self.backend.follow_volumes();
            // Once it showed, the others had the level asked for last.
            let shown = level(&mut self.backend, self.default) as f32;
            let has = shown > 0.0 && (self.wanted.0 - shown).abs() < ROUNDED;
            if id == self.default && self.streams && !self.silent && has {
                self.kept = self.law(false);
            }
        }
        // The user's last number counts, if only for this moment.
        if id == self.default && self.folding.take().is_some() {
            self.check();
        }
    }

    /// What the others keep is between `least` and the law's: the output rounds
    /// it, and above the anchor they move in bigger steps than it does (S500).
    fn rounds_kept(&mut self, least: f64) {
        let Offset { k_db, anchor_db } = self.offset;
        let steep = (1.0 + k_db.min(0.0) / anchor_db.min(-1.0)).max(1.0);
        let stored = self.backend.stored_master();
        let gain = stored.and_then(|stored| stored.gain_db);
        let slack = 3.0 * STEP_DB * steep;
        let near = |gain: &f64| (least - slack..=self.kept + slack).contains(gain);
        if let Some(gain) = gain.map(|gain| gain.min(0.0)).filter(near) {
            self.kept = gain;
        }
    }

    /// The user moves the system's slider or presses its keys, and AudioSync
    /// is told only after a stop (S506).
    fn moves_untold(&mut self, was: (&str, (f32, bool))) {
        let (id, to) = (self.shown(), self.notices.position());
        let to = self.apart(id, to);
        // For half a second after AudioSync's write, a fold's too, a louder
        // level may be an older one's.
        let asked = (self.backend.master_volume() / 100.0) as f32;
        if to > self.wanted.0.min(asked) {
            self.lands();
            self.written(was, None);
        }
        self.steps
            .push(format!("the system's slider to {to}, told later"));
        self.lands_first(id);
        self.moves_on(to);
        self.backend.hold_volume_notifications(true);
        let was = volume(&mut self.backend, id);
        self.backend.set_output_level(id, to);
        self.slides(was, id);
    }

    /// The user drags Master, and some of what that writes shows, unheard.
    /// Returns where they left it.
    fn drags(&mut self, was: (&str, (f32, bool))) -> f32 {
        let (to, before) = (self.notices.position(), self.wanted.0);
        let back = self.notices.coin().then_some(before);
        for to in [to, back.unwrap_or_else(|| self.notices.position())] {
            self.steps.push(format!("the master to {to}"));
            self.moves_on(to);
            self.backend.set_master_volume(f64::from(to) * 100.0);
            self.since_fold = self.since_fold.map(|top| top.max(to));
            self.moves((to, false));
            self.written(was, None);
        }
        let shows = self.notices.below(6);
        self.steps
            .push(format!("{shows} late writes show, unheard"));
        for _ in 0..shows {
            self.backend.apply_late_write();
            self.fold_lands();
        }
        self.wanted.0
    }

    /// The user moves the volume before the fold shows: the others go on from
    /// the level the slider showed.
    fn moves_on(&mut self, to: f32) {
        let (found, ..) = self.folded_at;
        let shown = (self.backend.master_volume() / 100.0) as f32;
        let at_found = |at: f32| (at - found).abs() < ROUNDED;
        // Where the slider already stands there is no move.
        let stays = !at_found(shown) && !at_found(to) || (shown - to).abs() < 1e-4;
        if self.folding.is_none() || stays {
            return;
        }
        if at_found(to) && !at_found(shown) {
            // From now on the slider is there by the user's own move.
            self.folded_at.0 = f32::NAN;
        } else {
            self.folding = None;
            self.arrives(Some(found));
        }
    }

    /// The fold's level may show for a moment only, before a later write.
    fn fold_lands(&mut self) {
        if self.folding.is_none() {
            return;
        }
        let position = level(&mut self.backend, self.default) as f32;
        // A move from before the fold may have been to about the same level.
        let shows = |to: f32| {
            (to - position).abs() < ROUNDED && !self.backend.awaits_level(self.default, to)
        };
        if self.folding.is_some_and(shows) {
            self.folding = None;
        }
    }

    fn land_writes(&mut self) {
        while self.backend.apply_late_write() {
            self.fold_lands();
            self.backend.follow_volumes();
        }
    }

    /// Every write waiting shows, and has had its time.
    fn lands(&mut self) {
        self.land_writes();
        self.backend.follow_volumes();
        self.backend.hold_ui_loop(LATE_WRITE * 2);
        self.backend.follow_volumes();
        // A move taken for AudioSync's own is copied only now.
        self.land_writes();
        if self.put_back.take().is_some() && self.streams && self.shown() == CABLE {
            let shown = volume(&mut self.backend, CABLE);
            let heard = volume(&mut self.backend, self.default);
            let same = (shown.0 - heard.0).abs() <= ROUNDED && shown.1 == heard.1;
            assert!(
                same,
                "the stand-in stays at {shown:?} where the output is at {heard:?}"
            );
        }
        self.check();
        let last = self.heard.pop();
        self.heard = last.into_iter().collect();
    }

    /// The writes since the last step: to the silent output any, to the
    /// default one the user's level, its own or the one fold, and to no other.
    /// Returns the fold's.
    fn written(&mut self, (left, before): (&str, (f32, bool)), found: Option<f32>) -> Option<f32> {
        let id = self.shown();
        let shown = volume(&mut self.backend, id);
        let now = volume(&mut self.backend, self.default);
        let mut fold = None;
        // Beside another default an output AudioSync plays on goes down in its own
        // volume (S525), which `Rounds` holds to the law, also until AudioSync
        // hears that it is the default again. No write raises it over its user's
        // level or takes off its user's mute.
        let (default, wanted, kept) = (self.default, self.wanted.0, self.beside.clone());
        let all_on = self.zero.as_ref().is_some_and(|zero| zero.on);
        let follower = |id: &str| {
            let follows = (id == SPEAKERS || all_on) && (id != default || id != left);
            let (own, muted) = kept.get(id).copied().filter(|_| follows)?;
            Some((if id == default { wanted } else { own }, muted))
        };
        let is_silent = |(at, muted): (f32, bool)| muted || at == 0.0;
        let silent = self.silent
            || [self.wanted, shown, before, now].into_iter().any(is_silent)
            || gain_of(&self.backend, DESK) == Some(0.0);
        self.ours &= now.1;
        let mut by_chance = false;
        let writes = self.backend.volume_record().writes();
        // A master that was at 0 only until the next write showed.
        let comes_off = |on: &str, at: usize| {
            let unmutes =
                |write: &VolumeWrite| matches!(write, VolumeWrite::Unmute { id } if id == on);
            writes[at..].iter().any(unmutes)
        };
        for (at, write) in writes.iter().enumerate().skip(self.writes) {
            let (id, allowed) = match write {
                VolumeWrite::Level { id, level } => {
                    let users = [self.wanted.0, shown.0, before.0, now.0]
                        .iter()
                        .any(|user| (user - level).abs() < ROUNDED);
                    // It may be at a level of the user's by chance.
                    let folds = id == self.default
                        && fold.is_none_or(|last| by_chance && *level < last)
                        && found.is_some_and(|found| *level < found);
                    if folds {
                        fold = Some(*level);
                        by_chance = users;
                    }
                    // The slider the user sees rises to no other level than
                    // the default output's own, or its own after a session.
                    let highest = self.wanted.0.max(before.0).max(now.0).max(self.passed);
                    // Until the fold shows, the slider is where it was found.
                    let shows = self.folding.map(|_| self.folded_at.0);
                    let given = [0.33, self.taken].into_iter();
                    let given = given.chain(self.put_back.map(|(asked, _)| asked));
                    let mut given = given.chain(shows);
                    let given_back = given.any(|given| (given - level).abs() < ROUNDED);
                    assert!(
                        id != CABLE || given_back || *level <= highest + ROUNDED,
                        "the stand-in went to {level}, above {highest}"
                    );
                    let keeps = id == left && (before.0 - level).abs() < ROUNDED;
                    (
                        id,
                        keeps
                            || id == self.default && (users || folds)
                            || follower(id).is_some_and(|(own, _)| *level <= own + ROUNDED),
                    )
                }
                VolumeWrite::Mute { id } => (
                    id,
                    [left, self.default].contains(&id.as_str())
                        && (self.wanted.1 || shown.1 || now.1)
                        || follower(id)
                            .is_some_and(|(_, muted)| muted || silent || comes_off(id, at)),
                ),
                VolumeWrite::Unmute { id } => (
                    id,
                    [left, self.default].contains(&id.as_str())
                        && !(self.wanted.1 && shown.1 && now.1)
                        || follower(id).is_some_and(|(_, muted)| id == default || !muted),
                ),
            };
            assert!(id == CABLE || allowed, "{write:?} is no move of the user's");
        }
        self.writes = writes.len();
        if let Some(found) = found.filter(|found| fold.is_some() && self.late && *found == now.0) {
            self.folding = fold;
            self.folded_at = (found, self.writes, Duration::ZERO);
        }
        fold
    }

    /// Whether a first start lowers the default output from `found`: one never
    /// switched on has no row to fold, and none goes under its lowest level
    /// (S502 step 2).
    fn folds(&mut self, found: f32) -> bool {
        use crate::audio::controller::Driver;
        let remembered = &self.backend.local_volumes.stored.remembered;
        let has_a_row =
            self.backend.policy.has_settings(self.default) || remembered.contains_key(self.default);
        let reading = self.backend.driver_mut().master_reading(self.default);
        let lowest_db = reading.unwrap().lowest_db;
        has_a_row && position_db(f64::from(found) * 100.0) > lowest_db
    }

    /// The others keep their gain at the new default output's level, which
    /// is `fold` once that write shows.
    fn arrives(&mut self, fold: Option<f32>) {
        self.keeps_last_heard();
        let position = fold.map_or_else(|| level(&mut self.backend, self.default), f64::from);
        let db = position_db(position * 100.0);
        self.offset = if position > 0.0 {
            Offset {
                k_db: self.kept - db,
                anchor_db: db,
            }
        } else {
            Offset::default()
        };
    }

    /// A move without its half second (S496), or one while the others are
    /// silent, may not count: what they played before it does (S506).
    fn keeps_last_heard(&mut self) {
        let stored = self.backend.stored_master();
        let gain = stored
            .and_then(|stored| stored.gain_db)
            .map(|gain| gain.min(0.0));
        let near = |gain: &f64, heard: &f64| (gain - heard).abs() < 3.0 * STEP_DB;
        let ends = [self.heard.first(), self.heard.last()];
        let played = |gain: &f64| ends.iter().flatten().any(|heard| near(gain, heard));
        let last = gain.filter(|gain| self.late && played(gain));
        self.kept = last.unwrap_or(self.kept);
    }

    /// Once everything has settled, a move of the user's gives what the law
    /// says, on the default output too.
    fn ends(&mut self) {
        self.lands();
        let id = self.shown();
        // Where it already stands there is no move.
        let at = level(&mut self.backend, id);
        let to: f32 = if (at - 0.4).abs() < 0.05 { 0.5 } else { 0.4 };
        self.steps.push(format!("the last move to {to}"));
        self.since_fold = None;
        self.backend.set_output_level(id, to);
        self.silent = false;
        self.touched();
        self.backend.follow_volumes();
        self.late = false;
        self.lands();
        let position = level(&mut self.backend, self.default);
        let there = (position - f64::from(to)).abs() < 0.01;
        assert!(there, "the output is at {position}");
    }

    /// What the last step left, for the log of a failure.
    fn note(&mut self) {
        let (position, muted) = volume(&mut self.backend, self.default);
        let state = format!(
            "; {} at {position:.3} muted {muted}, others {:?}, master {:.1} {:?}, {:?}, kept {:.2}, \
             wanted {:?}, folding {:?}, stored {:?}",
            self.default,
            gain_of(&self.backend, DESK),
            self.backend.master_volume(),
            self.backend.master_view().silence,
            self.offset,
            self.kept,
            self.wanted,
            self.folding,
            self.backend.stored_master().map(|stored| (
                stored.gain_db,
                stored.k_db,
                stored.silent,
                stored.folded,
                self.shown()
            )),
        );
        if let Some(step) = self.steps.last_mut() {
            step.push_str(&state);
        }
    }

    fn check(&mut self) {
        self.note();
        let (position, muted) = volume(&mut self.backend, self.default);
        self.read = position;
        self.since_fold = self.since_fold.map(|top| top.max(self.wanted.0));
        self.fold_lands();
        if !self.streams {
            if let Some(zero) = &mut self.zero {
                zero.over.values_mut().for_each(|over| over.now = false);
            }
            return;
        }
        if self.zero.is_some() {
            if self.untouched() {
                self.listens();
            }
            return;
        }
        let Some(gain) = gain_of(&self.backend, DESK) else {
            return;
        };
        assert!(
            !self.silent || gain == 0.0,
            "the others play although the last default output went silent"
        );
        let others = 20.0 * f64::from(gain).log10() - row_db(60.0, 0.0);
        // The device's rounding, at the arrival and now.
        let slack = 3.0 * STEP_DB;
        // The user's unmuting counts before it shows, as the level does.
        let muted = muted && (self.folding.is_none() || self.wanted.1);
        // The same output keeps its K at the next start (S506): until the move
        // made before the fold showed shows, the others have what they had
        // before it.
        let (found, ..) = self.folded_at;
        let from_found = self.offset.anchor_db - position_db(f64::from(found) * 100.0);
        let still_found = (position - found).abs() < ROUNDED
            && from_found.abs() < STEP_DB
            && self.backend.awaits_level(self.default, self.wanted.0);
        let older = |top: f32| position > top + ROUNDED && !still_found;
        let law = if !muted && (self.folding.is_some() || self.since_fold.is_some_and(older)) {
            // The level they had, or the one the user's highest number gives.
            let own = self.since_fold.unwrap_or(self.wanted.0);
            let kept = self.had.map_or(self.kept, |had| had.max(self.kept));
            kept.max(self.law_at(f64::from(own), muted))
        } else {
            self.law(muted)
        };
        assert!(
            others <= law + slack,
            "the others play at {others} dB where the law gives {law}"
        );
        // The mute the user undid right before the start may still show.
        let mutes = self.shown() == CABLE && self.put_back.is_some_and(|(_, muted)| muted);
        if !self.late && !self.silent && !mutes {
            assert!(
                law == others || others >= law - slack,
                "the others play at only {others} dB where the law gives {law}"
            );
        }
        if gain > 0.0 {
            self.heard.push(others);
        }
        // What a held slider sends next is a move from the number it was
        // taken at, or counts for nothing.
        if self.folding.is_none() {
            let (epoch, k_db) = (self.backend.master_view().epoch, self.offset.k_db);
            let louder = self
                .held
                .filter(|held| held.0 == epoch)
                .map(|held| k_db - held.1);
            assert!(
                louder.is_none_or(|louder| louder <= slack),
                "a held slider plays the others {louder:?} dB louder"
            );
            let on = self.backend.master_volume() > 0.0;
            self.held = on.then_some((epoch, k_db));
        }
        // A level the user left before it showed is none the others had, nor
        // is one while they wait.
        let moved = (self.wanted.0 - position).abs() < ROUNDED;
        if position > 0.0 && !self.silent && self.folding.is_none() && moved {
            self.kept = self.law(false);
        }
        if self.default == SPEAKERS && !self.late {
            self.check_balance();
        }
    }

    fn check_balance(&self) {
        let Some(channels) = self.backend.channels(SPEAKERS) else {
            return;
        };
        if channels[0] > 0.0 {
            let apart = 20.0 * f64::from(channels[0] / channels[1]).log10();
            let set = 20.0 * 3.43_f64.log10();
            assert!(
                (apart - set).abs() <= STEP_DB,
                "the channels are {apart} dB apart, not {set}"
            );
        }
    }
}

// covers: S496, S500, S502, S506
#[test]
fn in_any_order_no_other_speaker_is_louder_than_the_law_and_only_the_users_moves_are_written() {
    let failed = std::sync::Mutex::new(Vec::new());
    let seeds = |first: u64| {
        for seed in (first..1000).step_by(4) {
            let mut walk = Walk::new(seed);
            let steps = std::panic::AssertUnwindSafe(|| {
                for _ in 0..40 {
                    walk.step();
                }
                walk.ends();
            });
            if let Err(panic) = std::panic::catch_unwind(steps) {
                let words = panic.downcast_ref::<&str>().map(|why| (*why).to_owned());
                let why = panic.downcast_ref::<String>().cloned().or(words);
                failed.lock().unwrap().push((walk.steps, seed, why));
            }
        }
    };
    std::thread::scope(|scope| {
        for first in 0..4 {
            let seeds = &seeds;
            scope.spawn(move || seeds(first));
        }
    });
    let mut failed = failed.into_inner().unwrap();
    failed.sort_by_key(|(steps, seed, _)| (steps.len(), *seed));
    // The shortest of each kind of failure, told apart by the words.
    let mut kinds = std::collections::BTreeMap::<String, usize>::new();
    for (steps, seed, why) in &failed {
        let words = why.clone().unwrap_or_default();
        let kind = kinds
            .entry(words.split(char::is_numeric).next().unwrap().to_owned())
            .or_default();
        *kind += 1;
        if *kind <= 3 {
            eprintln!("seed {seed}: {why:?} after {steps:#?}");
        }
    }
    eprintln!("{kinds:#?}");
    assert!(failed.is_empty(), "{} of 1000 seeds failed", failed.len());
}

/// The least time between two moves of a user's.
const MOVE: Duration = Duration::from_millis(100);

/// `db`, or the lowest level the mock's outputs have.
fn audible(db: f64) -> f64 {
    if db.is_finite() { db.max(-65.25) } else { db }
}

/// Speakers and headphones that both play while the default output moves
/// between them in random order, with the level each was given by its user.
struct Rounds {
    backend: MockBackend,
    stand_in: Option<(Shared<Fake>, Shared<Store>)>,
    random: Random,
    source: SourceId,
    untagged: bool,
    late: bool,
    streams: bool,
    default: &'static str,
    unplugged: bool,
    /// The level the user has each output at, in dB, whatever Master says.
    chosen: BTreeMap<&'static str, f64>,
    /// The highest one they gave an output that never was a stream's default: a start or a stop may
    /// bring that back (S472).
    given: BTreeMap<&'static str, f64>,
    /// The position each last got by hand beside another default.
    by_hand: BTreeMap<&'static str, f64>,
    /// The one of those a start was giving each that was left before its fold showed: what a stop gives
    /// back (S527). After a relaunch AudioSync knows it only until that one is the default again.
    homes: BTreeMap<&'static str, (f64, bool)>,
    /// The position an unmute at 0 may bring back each one that had one as the default: the last from 5
    /// up its user gave it, beside another default too (S493).
    unmutes_to: BTreeMap<&'static str, f64>,
    /// The one from before a level its user gave it beside another default while nothing played, which
    /// Unmute at 0 still brings back, until a repair of its own (S493).
    unmutes_older: BTreeMap<&'static str, f64>,
    /// The orders where a check is left to such a repair.
    left_out: Vec<String>,
    /// The speakers refuse a mute while they play beside another default.
    unmutable: bool,
    /// The rows of the two, and what each one's volume last hadn't taken of its way down, in dB (S528).
    rows: BTreeMap<&'static str, (f64, f64)>,
    /// The headphones' one fold isn't through, which takes their row into their volume and, lost, gives
    /// it back (S502).
    folding: bool,
    /// The outputs the user muted.
    muted: std::collections::BTreeSet<&'static str>,
    /// The desk's gain as each output that was the default was left, or was
    /// given a level of its own since.
    desk: BTreeMap<&'static str, f64>,
    /// Its last gain above silence, which an output left between streams counts from (S529).
    last_desk: f64,
    /// The last stream's default output.
    streamed: &'static str,
    /// The outputs a stop or a kill left as they played, with a mute of AudioSync's too (S527).
    left_muted: std::collections::BTreeSet<&'static str>,
    /// The first steps, where chance alone plays an order too seldom.
    opening: std::slice::Iter<'static, u64>,
    /// The outputs that were the default of a stream.
    masters: std::collections::BTreeSet<&'static str>,
    /// The default output from this step on whose level from before says nothing of the one it gets.
    newcomer: Option<&'static str>,
    /// The output whose level is read again once every write shows: the new
    /// default for its fold, or after a start one that never was the default,
    /// for the level remembered for it (S472, whose own races aren't counted here).
    folds: Option<&'static str>,
    /// One whose user's last move loses to its fold: once all shows it is at the folded level, also
    /// when it isn't the default any more (S502), and at most at the level beside it, in dB.
    loses: Option<(&'static str, f64)>,
    /// The default output of a start that folds it, once, and only down (S502).
    lowers: Option<&'static str>,
    /// Raised or unmuted by their user since each was last left as the default.
    woken: std::collections::BTreeSet<&'static str>,
    /// Left as the default before its user's last move of the master showed.
    owed: std::collections::BTreeSet<&'static str>,
    /// The checks left until what was turned up plays.
    raised: u8,
    steps: Vec<String>,
}

impl Rounds {
    fn new(seed: u64) -> Rounds {
        let mut random = Random(seed);
        let (untagged, late, stands_in) = (random.coin(), random.coin(), random.coin());
        let source = if random.coin() {
            SourceId::WholeSystem
        } else {
            SourceId::App { root_pid: 4242 }
        };
        let mut backend = backend(untagged);
        backend.add_app(4242, "player.exe");
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.9);
        let stand_in = stands_in.then(|| with_stand_in(&mut backend));
        let mut rounds = Rounds {
            backend,
            stand_in,
            steps: vec![format!(
                "{source:?}, untagged {untagged}, late {late}, stand-in {stands_in}"
            )],
            random,
            source,
            untagged,
            late,
            streams: true,
            default: SPEAKERS,
            unplugged: false,
            chosen: BTreeMap::from([
                (SPEAKERS, position_db(70.0)),
                (HEADSET, position_db(90.0)),
                (DESK, row_db(60.0, 0.0)),
            ]),
            given: BTreeMap::from([(HEADSET, position_db(90.0))]),
            by_hand: BTreeMap::new(),
            homes: BTreeMap::new(),
            unmutes_to: BTreeMap::from([(SPEAKERS, 0.7)]),
            unmutes_older: BTreeMap::new(),
            left_out: Vec::new(),
            // Some of those silent by Master as the speakers are the default again too.
            unmutable: matches!(seed % 16, 8..=10 | 12),
            rows: BTreeMap::new(),
            folding: true,
            muted: std::collections::BTreeSet::new(),
            desk: BTreeMap::new(),
            last_desk: f64::NAN,
            streamed: SPEAKERS,
            left_muted: std::collections::BTreeSet::new(),
            opening: match seed % 8 {
                // Silent by Master as it is the default again, over a stop and over a quit.
                0 => [8, 4, 8, 12, 8, 0, 12].iter(),
                4 => [8, 4, 8, 13, 8, 0, 12].iter(),
                // The default only between two starts.
                1 => [8, 0, 12, 8, 8, 12].iter(),
                5 => [8, 0, 13, 8, 8, 12].iter(),
                _ => [].iter(),
            },
            masters: [SPEAKERS].into(),
            newcomer: None,
            folds: None,
            loses: None,
            lowers: None,
            woken: std::collections::BTreeSet::new(),
            owed: std::collections::BTreeSet::new(),
            raised: 0,
        };
        rounds.readies();
        rounds.backend.start(&rounds.source).unwrap();
        lets_time_pass(&mut rounds.backend);
        rounds.reads_the_rows();
        rounds
    }

    fn reads_the_rows(&mut self) {
        let row = |id| (id, (self.backend.policy.settings(id).volume, 0.0));
        self.rows = [SPEAKERS, HEADSET].map(row).into();
    }

    /// A row only goes down, and by no more than its volume hadn't taken: silent, by what it hadn't
    /// before that.
    fn checks_the_rows(&mut self) {
        for id in [SPEAKERS, HEADSET] {
            let row = self.backend.policy.settings(id).volume;
            let (was, mut short) = self.rows[id];
            let least = follower_row(was, short - STEP_DB);
            let folds = id == HEADSET && self.folding;
            assert!(
                folds || (least..=was).contains(&row),
                "{id}'s row went from {was} to {row}, its volume {short} dB short"
            );
            if self.streams && self.default != id && !(id == HEADSET && self.unplugged) {
                let desk = self.desk.get(id).copied().filter(|desk| desk.is_finite());
                let by = (gain_db(&self.backend, DESK) - desk.unwrap_or(0.0)).min(0.0);
                // One still on its way takes its part.
                let own = self.due_level(id);
                let own = own.unwrap_or_else(|| level(&mut self.backend, id));
                let now = (self.chosen[id] + by - position_db(own * 100.0)).min(0.0);
                short = Some(now).filter(|now| now.is_finite()).unwrap_or(short);
            } else if self.default == id {
                short = 0.0;
            }
            self.rows.insert(id, (row, short));
        }
        if self.streams && self.default == HEADSET && self.backend.oldest_late_write().is_none() {
            let stored = self.backend.stored_master();
            let folded = stored.is_some_and(|stored| stored.folded.contains(HEADSET));
            let through = folded && self.backend.folds_on_their_way().is_empty();
            self.folding &= !through;
        }
    }

    fn readies(&mut self) {
        self.backend.set_output_enabled(HEADSET, true).unwrap();
        self.backend.set_output_volume(HEADSET, 100.0);
        self.backend.list_outputs().unwrap();
        if self.late {
            self.backend.delay_volume_writes();
        }
    }

    fn notes_the_desk(&mut self, id: &'static str) {
        if self.streams {
            self.desk.insert(id, gain_db(&self.backend, DESK));
        }
    }

    /// Its user moves `id`: at rest, whether the master went first isn't known.
    fn counts_from_here(&mut self, id: &'static str) {
        if !self.desk.contains_key(id) {
            return;
        }
        if self.streams {
            self.notes_the_desk(id);
        } else if id != self.streamed {
            self.desk.insert(id, f64::NAN);
        }
    }

    fn heard(&mut self) -> BTreeMap<&'static str, f64> {
        let ids = [SPEAKERS, HEADSET, DESK].into_iter();
        ids.filter(|id| *id != HEADSET || !self.unplugged)
            .map(|id| (id, audible(heard_db(&mut self.backend, id))))
            .collect()
    }

    /// What `id`'s own volume reads, or AudioSync keeps for it, is the level its user has it at.
    fn takes_the_level(&mut self, id: &'static str, position: f64) {
        let db = position_db(position * 100.0);
        self.chosen.insert(id, db);
        self.given.entry(id).and_modify(|most| *most = most.max(db));
        if position >= 0.05 {
            self.unmutes_to.entry(id).and_modify(|to| *to = position);
        }
        self.folds = self.folds.filter(|folds| *folds != id);
        self.loses = self.loses.filter(|(loses, _)| *loses != id);
        self.lowers = self.lowers.filter(|lowers| *lowers != id);
    }

    /// Folded, `id` is at `position` from here, but no louder than its user had it or than `most`, in dB.
    fn is_folded(&mut self, id: &'static str, position: f64, most: f64) {
        let most = master_for_gain(most.max(self.chosen[id])) / 100.0;
        self.takes_the_level(id, position.min(most));
    }

    /// Something was turned up: a late write is followed at the check after it shows.
    fn raises(&mut self) {
        self.raised = if self.late { 2 } else { 1 };
    }

    fn moves_the_default(&mut self, to: &'static str) {
        let left = self.default;
        self.default = to;
        if let Some((home, known)) = self.homes.get(to).copied()
            && !(self.streams && known)
        {
            self.homes.remove(to);
            if !self.streams {
                self.chosen.insert(to, position_db(home * 100.0));
            }
        }
        if self.streams {
            let first = self.masters.insert(to);
            // The system plays there itself: past the row and Master the first time, as in every
            // version so far and a repair of its own, and past a mute that doesn't show yet.
            let itself = self.source == SourceId::WholeSystem
                && (first || self.backend.oldest_late_write().is_some());
            // Only the others stay silent after a silent master (S506), and one its user raised or
            // unmuted by hand meanwhile plays as it was left.
            let own = first || self.woken.contains(to) || (self.unmutable && to == SPEAKERS);
            self.woken.remove(left);
            // The quieter level counted while its user's last move hadn't shown (S529).
            if itself || self.owed.remove(to) || (own && self.others_are_silent()) {
                self.newcomer = Some(to);
            }
            if self.backend.oldest_late_write().is_some() {
                self.owed.insert(left);
            }
        }
        let due = self.due_level(left);
        self.backend.set_default_output(to);
        self.refuses_a_mute();
        if let Some((fake, _)) = &self.stand_in {
            let mut fake = fake.0.borrow_mut();
            fake.console = Some(to.to_owned());
            fake.multimedia = Some(to.to_owned());
        }
        if self.streams {
            self.desk.remove(to);
            self.notes_the_desk(left);
            self.streamed = to;
        } else if left == self.streamed && self.backend.oldest_late_write().is_none() {
            self.desk.entry(left).or_insert(self.last_desk);
        }
        follow_default(&mut self.backend);
        // Left before its fold showed, it goes down from the level it was folded to.
        if self.folds.replace(to) == Some(left)
            && let Some(stored) = self.backend.stored_master()
            && let Some(kept) = stored.followers.get(left)
        {
            // It keeps the level it had, also one still on its way (S529), and one that never was the
            // default had its own from the system (S472).
            let position = due.unwrap_or(kept.position);
            let given = self.given.remove(left);
            self.is_folded(left, position, given.unwrap_or(f64::NEG_INFINITY));
            if kept.found.is_some() && !self.homes.contains_key(left) {
                self.homes.insert(left, (self.by_hand[left], true));
            }
        }
    }

    fn leaves_out(&mut self, why: String) {
        let steps = self.steps.join("; ");
        self.left_out.push(format!("{why} after {steps}"));
    }

    /// The level last written to `id`, while that doesn't show.
    fn due_level(&self, id: &str) -> Option<f64> {
        let writes = self.backend.volume_record().writes();
        let last = writes.iter().rev().find_map(|write| match write {
            VolumeWrite::Level { id: on, level } if on == id => Some(*level),
            _ => None,
        })?;
        let waits = self.backend.awaits_level(id, last);
        waits.then_some(f64::from(last))
    }

    fn refuses_a_mute(&mut self) {
        let refuses = self.unmutable && self.default != SPEAKERS;
        self.backend.refuse_mute_writes_to(SPEAKERS, refuses);
    }

    /// A stop leaves the default output as it plays, muted too, but AudioSync's own mute is still no
    /// one else's (S527).
    fn keeps_the_mute(&mut self) {
        let shown = self.backend.oldest_late_write().is_none();
        if !shown || volume(&mut self.backend, self.default).1 {
            self.left_muted.insert(self.default);
        }
        self.homes.remove(self.default);
    }

    fn others_are_silent(&self) -> bool {
        gain_of(&self.backend, DESK) == Some(0.0)
    }

    /// The other of the two, which the default output's volume isn't.
    fn follower(&self) -> Option<&'static str> {
        match self.default {
            SPEAKERS => (!self.unplugged).then_some(HEADSET),
            _ => Some(SPEAKERS),
        }
    }

    /// `span` goes by, in which every write shows that is as late as S496 lets it be.
    fn waits(&mut self, span: Duration) {
        while (self.backend.oldest_late_write()).is_some_and(|age| age + span >= LATE_WRITE) {
            self.backend.apply_late_write();
            self.backend.follow_volumes();
        }
        passes(&mut self.backend, span);
    }

    fn step(&mut self) {
        // No third move of a user's comes before the first one's write shows.
        let before = self.heard();
        self.waits(MOVE);
        while (self.backend.oldest_late_write()).is_some_and(|age| age >= MOVE * 2) {
            self.backend.apply_late_write();
            self.backend.follow_volumes();
        }
        self.check(self.streams.then_some(before));
        let mut before = self.heard();
        let (was, left) = (self.streams, self.default);
        let other = self.follower().unwrap_or(left);
        let row = row_db(self.backend.policy.settings(other).volume, 0.0);
        let opens = self.opening.len() == 1;
        let next = self.opening.next().copied();
        match next.unwrap_or_else(|| self.random.below(16)) {
            0..=3 => {
                let to = self.random.position();
                self.steps.push(format!("the master to {to}"));
                // While its fold doesn't show, any move may be one up from there.
                if f64::from(to) * 100.0 > self.backend.master_volume()
                    || self.others_are_silent()
                    || self.folds == Some(self.default)
                {
                    self.raises();
                }
                self.backend.set_master_volume(f64::from(to) * 100.0);
                if !self.streams {
                    self.woken.insert(self.default);
                    self.counts_from_here(self.default);
                }
                self.takes_the_level(self.default, f64::from(to));
                self.homes.remove(self.default);
                self.muted.remove(self.default);
            }
            4 => {
                let muted = self.random.coin();
                self.steps.push(format!("the master's mute {muted}"));
                if !muted {
                    self.raises();
                }
                let was = self.backend.master_volume() / 100.0;
                self.backend.mute_master(muted);
                if muted {
                    self.muted.insert(self.default);
                } else {
                    // At 0 it brings back a level it had (S493).
                    let position = self.backend.master_volume() / 100.0;
                    let most = self.unmutes_to.get(self.default).copied();
                    let most = most.unwrap_or(1.0).max(was);
                    let near = |level: f64| (position - level).abs() <= f64::from(ROUNDED);
                    let older = self.unmutes_older.get(self.default).copied();
                    let louder = position > most + f64::from(ROUNDED);
                    if louder && older.is_some_and(near) {
                        self.leaves_out(format!("Unmute gives {position}, not {most},"));
                    } else {
                        assert!(!louder, "Unmute gives {position}, not {most}");
                    }
                    self.takes_the_level(self.default, position);
                    if (position - was).abs() > f64::from(ROUNDED) {
                        self.homes.remove(self.default);
                    }
                    if !self.streams {
                        self.counts_from_here(self.default);
                    }
                    self.muted.remove(self.default);
                }
            }
            5 | 6 => {
                let Some(id) = self.follower() else { return };
                lets_time_pass(&mut self.backend);
                let now = level(&mut self.backend, id) as f32;
                let mut to = self.random.position();
                if (to - now).abs() < 0.05 {
                    to = (to + 0.1) % 1.0;
                }
                self.steps.push(format!("{id}'s own slider to {to}"));
                self.raises();
                if to >= 0.05 {
                    let was = self.unmutes_to.get(id).filter(|_| !self.streams);
                    if let Some(was) = was.copied() {
                        self.unmutes_older.entry(id).or_insert(was);
                    } else {
                        self.unmutes_older.remove(id);
                    }
                }
                self.woken.insert(id);
                self.backend.set_output_level(id, to);
                self.backend.follow_volumes();
                self.takes_the_level(id, f64::from(to));
                self.by_hand.insert(id, f64::from(to));
                self.homes.remove(id);
                self.counts_from_here(id);
            }
            7 => {
                let Some(id) = self.follower() else { return };
                lets_time_pass(&mut self.backend);
                // While Master is silent AudioSync may have muted it itself.
                if volume(&mut self.backend, id).1 != self.muted.contains(id) {
                    return;
                }
                let muted = self.random.coin();
                self.steps.push(format!("{id}'s own mute {muted}"));
                if !muted {
                    self.raises();
                }
                self.backend.mute_output(id, muted);
                if muted {
                    self.muted.insert(id);
                    self.woken.remove(id);
                } else {
                    self.muted.remove(id);
                    self.woken.insert(id);
                }
            }
            8 | 9 => {
                let Some(id) = self.follower() else { return };
                self.steps.push(format!("{id} is picked"));
                if !self.late {
                    lets_time_pass(&mut self.backend);
                }
                self.moves_the_default(id);
            }
            10 | 11 => {
                if !self.late {
                    lets_time_pass(&mut self.backend);
                }
                self.unplugged = !self.unplugged;
                if self.unplugged {
                    self.steps.push("the headphones out".to_owned());
                    self.folds = self.folds.filter(|id| *id != HEADSET);
                    self.backend.disconnect_output(HEADSET);
                    if self.default == HEADSET {
                        self.moves_the_default(SPEAKERS);
                    }
                } else {
                    self.steps.push("the headphones in".to_owned());
                    self.backend.connect_output(HEADSET, "Headset");
                    before.insert(HEADSET, f64::INFINITY);
                    self.moves_the_default(HEADSET);
                }
            }
            12 => {
                self.steps.push(format!("streams {}", !self.streams));
                if self.streams {
                    self.backend.stop();
                    self.keeps_the_mute();
                } else {
                    self.raises();
                    self.masters.insert(self.default);
                    self.desk.remove(self.default);
                    self.streamed = self.default;
                    self.left_muted.clear();
                    let stored = self.backend.stored_master();
                    let first = stored.is_none_or(|stored| !stored.folded.contains(self.default));
                    // A move that doesn't show yet loses to the output's one fold (S502), which
                    // counts from what it reads or was written before that.
                    let loses = first && self.backend.oldest_late_write().is_some();
                    let writes = self.backend.volume_record().writes();
                    let written = writes.iter().rev().filter_map(|write| match write {
                        VolumeWrite::Level { id, level } if *id == self.default => {
                            Some(position_db(f64::from(*level) * 100.0))
                        }
                        _ => None,
                    });
                    let reads = position_db(level(&mut self.backend, self.default) * 100.0);
                    let most = written.take(2).fold(reads, f64::max);
                    self.lowers = (first && !loses).then_some(self.default);
                    self.backend.start(&self.source).unwrap();
                    let remembered = self.follower().filter(|id| !self.masters.contains(id));
                    self.loses = loses.then_some((self.default, most)).or(self.loses);
                    self.folds = remembered.or(self.folds);
                }
                self.streams = !self.streams;
            }
            13 => self.is_killed(),
            _ => {
                let span = Duration::from_millis(self.random.below(800));
                self.steps.push(format!("{span:?} pass"));
                self.waits(span);
            }
        }
        self.backend.follow_volumes();
        // The system plays there itself (S470), past what the row took of a volume at its lowest (S502).
        if self.default == other && other != left && self.source == SourceId::WholeSystem {
            before.entry(other).and_modify(|was| *was -= row);
        }
        self.check(was.then_some(before));
        if opens && !self.late {
            self.check_the_follower();
        }
    }

    fn check(&mut self, mut before: Option<BTreeMap<&'static str, f64>>) {
        if let (Some(newcomer), Some(before)) = (self.newcomer.take(), &mut before) {
            before.remove(newcomer);
        }
        let heard = self.heard();
        let shown = self.backend.oldest_late_write().is_none();
        if shown {
            let away = self.unplugged;
            let lowers = self.lowers.take_if(|id| *id != HEADSET || !away);
            let loses = self.loses.take_if(|(id, _)| *id != HEADSET || !away);
            let folds = self.folds.take();
            let folds = folds.map(|id| (id, self.given.get(id).copied()));
            let folds = folds.map(|(id, given)| (id, given.unwrap_or(f64::NEG_INFINITY)));
            let lowers = lowers.map(|id| (id, f64::NEG_INFINITY));
            for (id, most) in [lowers, folds, loses].into_iter().flatten() {
                let position = level(&mut self.backend, id);
                self.is_folded(id, position, most);
                if self.masters.contains(id) {
                    self.given.remove(id);
                }
            }
            let position = level(&mut self.backend, self.default);
            if position >= 0.05 {
                self.unmutes_to.insert(self.default, position);
                self.unmutes_older.remove(self.default);
            }
        }
        self.checks_the_rows();
        // What a fold took reads up to a step of the device off once it shows.
        let step = if self.late { 0.75 } else { STEP_DB };
        if self.streams {
            self.last_desk = Some(gain_db(&self.backend, DESK))
                .filter(|desk| desk.is_finite())
                .unwrap_or(self.last_desk);
            for (id, now) in &heard {
                let was = before.as_ref().and_then(|before| before.get(id));
                if let Some(was) = was.filter(|_| self.raised == 0) {
                    assert!(now <= &(was + step), "{id} went from {was} to {now} dB");
                }
                if shown {
                    let most = audible(self.chosen[id]);
                    assert!(now <= &(most + STEP_DB), "{id} at {now} dB, set to {most}");
                    let silent = self.muted.contains(id);
                    assert!(!silent || now.is_infinite(), "{id} muted, at {now} dB");
                }
            }
        }
        if shown {
            self.raised = self.raised.saturating_sub(1);
        }
    }

    /// Down with the desk from the level its user had it at, and no further.
    fn check_the_follower(&mut self) {
        lets_time_pass(&mut self.backend);
        self.check(None);
        let Some(id) = self.follower() else { return };
        let (now, chosen) = (heard_db(&mut self.backend, id), self.chosen[id]);
        // It took what a volume at its lowest couldn't (S528), which `checks_the_rows` holds it to.
        let row = row_db(self.backend.policy.settings(id).volume, 0.0);
        let Some(desk) = self.desk.get(id).filter(|desk| desk.is_finite()) else {
            return;
        };
        let by = (gain_db(&self.backend, DESK) - desk).min(0.0);
        if !self.muted.contains(id) && chosen.is_finite() && by.is_finite() {
            let (now, law) = (audible(now), audible(chosen + by + row));
            assert!((now - law).abs() < STEP_DB, "{id} at {now} dB, not {law}");
        }
    }

    fn is_killed(&mut self) {
        if self.unplugged {
            return;
        }
        self.steps.push("AudioSync is killed".to_owned());
        lets_time_pass(&mut self.backend);
        self.keeps_the_mute();
        for (_, known) in self.homes.values_mut() {
            *known = false;
        }
        self.backend = relaunched(&mut self.backend, self.default, None);
        self.backend.add_app(4242, "player.exe");
        self.backend.read_decibels(self.untagged);
        if let Some((fake, store)) = &self.stand_in {
            let switch = (Box::new(fake.clone()), Box::new(store.clone()));
            self.backend.set_default_switch(switch.0, switch.1);
        }
        self.readies();
        self.refuses_a_mute();
        self.reads_the_rows();
        self.streams = false;
    }

    /// Stopped, an output that was the default is at its user's own level.
    fn ends(&mut self) {
        self.steps.push("the end".to_owned());
        if self.streams {
            if !self.late {
                self.check_the_follower();
            }
            self.backend.stop();
        }
        lets_time_pass(&mut self.backend);
        let left = self.follower().filter(|id| self.desk.contains_key(id));
        let Some(id) = left else { return };
        let (level, muted) = volume(&mut self.backend, id);
        let now = audible(position_db(f64::from(level) * 100.0));
        let home = self.homes.get(id);
        let home = home.map(|(home, _)| position_db(home * 100.0));
        let chosen = audible(home.unwrap_or(self.chosen[id]));
        // Where a tagged write hadn't shown as it was left, the quieter of the two levels counts,
        // and a mute it would have taken off.
        let unseen = self.late && !self.untagged;
        let quieter = unseen && now < chosen;
        assert!(
            quieter || now == chosen || (now - chosen).abs() < STEP_DB,
            "{id} left at {now} dB, not {chosen}"
        );
        let mute = self.muted.contains(id);
        assert!(
            muted == mute || (muted && (unseen || self.left_muted.contains(id))),
            "{id} left with the mute {muted}, not {mute}"
        );
    }
}

// covers: S529, S525, S526, S527
#[test]
fn in_any_order_of_default_changes_no_output_is_louder_than_its_user_set_it() {
    // The last few failed before a repair.
    let known = [
        973, 1245, 1476, 1645, 1658, 2781, 2822, 5033, 5225, 5283, 5311, 5428, 5453, 12476,
    ];
    let seeds = || (0..600).chain(known);
    let mut failed = Vec::new();
    let mut left_out = Vec::new();
    for seed in seeds() {
        let mut rounds = Rounds::new(seed);
        let steps = std::panic::AssertUnwindSafe(|| {
            for _ in 0..30 {
                rounds.step();
            }
            rounds.ends();
        });
        if let Err(panic) = std::panic::catch_unwind(steps) {
            let text = panic.downcast_ref::<&str>().map(|text| (*text).to_owned());
            let why = panic.downcast_ref::<String>().cloned().or(text);
            let why = why.unwrap_or_default();
            let writes = rounds.backend.volume_record().writes();
            let last = writes[writes.len().saturating_sub(8)..].to_vec();
            rounds.steps.push(format!("last written {last:?}"));
            failed.push((rounds.steps, seed, why));
        }
        left_out
            .extend((rounds.left_out.iter()).map(|why| format!("left out, seed {seed}: {why}")));
    }
    eprintln!("{}\n{} left out", left_out.join("\n"), left_out.len());
    failed.sort_by_key(|(steps, seed, _)| (steps.len(), *seed));
    // The shortest of each kind of failure, told apart by the words.
    let mut kinds = std::collections::BTreeMap::<String, usize>::new();
    for (steps, seed, why) in &failed {
        let kind = kinds
            .entry(why.replace(|c: char| c.is_numeric() || ".-".contains(c), ""))
            .or_default();
        *kind += 1;
        if *kind <= 2 {
            eprintln!("seed {seed}: {why} after {steps:#?}");
        }
    }
    eprintln!("{kinds:#?}");
    let all = seeds().count();
    assert!(failed.is_empty(), "{} of {all} seeds failed", failed.len());
}

/// Random order 5283: headphones found at 90 % are given the 53 % their user had them at by a start, and
/// picked and left for the speakers before that or their fold shows. S502 counts the fold from the 90 %
/// they still show; the level S529 has them play at is as far below their user's own, which a stop gives
/// back (S527).
// covers: S529, S527, S472, S502, S525
#[test]
fn headphones_left_before_their_fold_shows_play_no_louder_than_their_user_last_set_them() {
    let scenes = ways()
        .into_iter()
        .flat_map(|way| [false, true].map(|moved| (way.clone(), moved)));
    for ((source, untagged), moved) in scenes {
        let (mut backend, before) = headphones_left_early(&source, untagged, 0.9, 1.0, Some(0.53));
        if moved {
            // Down and back before any of them shows.
            let master = backend.master_volume();
            backend.set_master_volume(master * 0.9);
            backend.set_master_volume(master);
        }
        let mut waits = true;
        while waits {
            let heard = heard_db(&mut backend, HEADSET);
            assert!(
                heard <= before + STEP_DB,
                "from {before} to {heard} dB, {source:?}, {untagged}, {moved}"
            );
            waits = backend.apply_late_write();
            let untold = heard_db(&mut backend, HEADSET);
            assert!(
                untold <= before + STEP_DB,
                "from {before} to {untold} dB for one look, {source:?}, {untagged}, {moved}"
            );
            backend.follow_volumes();
        }
        lets_time_pass(&mut backend);
        let now = level(&mut backend, HEADSET);
        let heard = heard_db(&mut backend, HEADSET);
        let gain = gain_db(&backend, HEADSET);
        assert!(
            now < 0.53 && gain > -STEP_DB && (before - heard).abs() < FOLD_STEP_DB,
            "from {before} to {heard} dB at {now}, {source:?}, {untagged}, {moved}"
        );
        for _ in 0..2 {
            backend.stop();
            lets_time_pass(&mut backend);
            let stopped = level(&mut backend, HEADSET);
            assert!(
                (stopped - 0.53).abs() < 0.001,
                "{stopped}, {source:?}, {untagged}, {moved}"
            );
            backend.start(&source).unwrap();
            let starts = heard_db(&mut backend, HEADSET);
            lets_time_pass(&mut backend);
            let again = heard_db(&mut backend, HEADSET);
            assert!(
                starts <= before + STEP_DB && (before - again).abs() < FOLD_STEP_DB,
                "from {before} to {starts} and {again} dB, {source:?}, {untagged}, {moved}"
            );
        }
        backend.stop();
        lets_time_pass(&mut backend);
        backend.set_default_output(HEADSET);
        follow_default(&mut backend);
        backend.start(&source).unwrap();
        lets_time_pass(&mut backend);
        let picked = level(&mut backend, HEADSET);
        assert!(
            (picked - 0.53).abs() < 0.001,
            "{picked}, {source:?}, {untagged}, {moved}"
        );
    }
}

/// The headphones of random orders 395 (`own` none) and 5283, picked again, and left and picked, before
/// their last write shows: AudioSync's gain covers that wait, and their row keeps nothing of it.
// covers: S525, S527, S528, S529
#[test]
fn headphones_picked_twice_before_their_volume_shows_keep_their_row_and_play_as_before() {
    for (source, untagged) in ways() {
        for own in [None, Some(0.53)] {
            for picks in [
                &[HEADSET][..],
                &[HEADSET, SPEAKERS],
                &[HEADSET, SPEAKERS, HEADSET, SPEAKERS],
            ] {
                let case = format!("{own:?}, {picks:?}, {source:?}, {untagged}");
                let (mut backend, before) = headphones_left_early(&source, untagged, 0.9, 1.0, own);
                let mut last = SPEAKERS;
                // The computer itself plays on its default, at the volume that shows.
                let plays_itself = source == SourceId::WholeSystem;
                for picked in picks {
                    last = *picked;
                    backend.set_default_output(picked);
                    follow_default(&mut backend);
                    let heard = heard_db(&mut backend, HEADSET);
                    assert!(
                        heard <= before + STEP_DB || (plays_itself && last == HEADSET),
                        "from {before} to {heard} dB on {last}, {case}"
                    );
                }
                let mut waits = true;
                while waits {
                    waits = backend.apply_late_write();
                    backend.follow_volumes();
                    let heard = heard_db(&mut backend, HEADSET);
                    assert!(
                        heard <= before + STEP_DB || (plays_itself && last == HEADSET),
                        "from {before} to {heard} dB, {case}"
                    );
                }
                lets_time_pass(&mut backend);
                let heard = heard_db(&mut backend, HEADSET);
                let row = backend.policy.settings(HEADSET).volume;
                assert!(
                    row == 100.0 && (before - heard).abs() < FOLD_STEP_DB,
                    "from {before} to {heard} dB with its row at {row}, {case}"
                );
                if let Some(own) = own.filter(|_| last == SPEAKERS) {
                    backend.stop();
                    lets_time_pass(&mut backend);
                    let stopped = level(&mut backend, HEADSET);
                    assert!(
                        (stopped - f64::from(own)).abs() < 0.001,
                        "{stopped}, {case}"
                    );
                }
            }
        }
    }
}

/// The same, but picked again as every write still on its way to them is lost.
// covers: S525, S528
#[test]
fn headphones_picked_again_whose_last_write_is_lost_play_no_louder_than_before() {
    for (source, untagged) in ways() {
        for own in [None, Some(0.53)] {
            let case = format!("{own:?}, {source:?}, {untagged}");
            let (mut backend, before) = headphones_left_early(&source, untagged, 0.9, 1.0, own);
            backend.set_default_output(HEADSET);
            follow_default(&mut backend);
            backend.delay_volume_writes();
            passes(&mut backend, Duration::from_millis(700));
            lets_time_pass(&mut backend);
            backend.set_default_output(SPEAKERS);
            follow_default(&mut backend);
            let mut waits = true;
            while waits {
                let heard = heard_db(&mut backend, HEADSET);
                assert!(
                    heard <= before + STEP_DB,
                    "from {before} to {heard} dB, {case}"
                );
                waits = backend.apply_late_write();
                backend.follow_volumes();
            }
            lets_time_pass(&mut backend);
            let heard = heard_db(&mut backend, HEADSET);
            assert!(
                heard <= before + STEP_DB && heard > before - 1.5,
                "from {before} to {heard} dB, {case}"
            );
        }
    }
}

/// How far below the level asked the mock takes a fold, as a card with steps of 0.75 dB does.
const FOLD_STEP_DB: f64 = 0.76;

/// Headphones found at `found`, set to `own` by their user in a session before, if any, and picked and
/// left for the speakers before anything written to them shows, on cards of `bend` times S71's dB; and
/// how loud they were there.
fn headphones_left_early(
    source: &SourceId,
    untagged: bool,
    found: f32,
    bend: f64,
    own: Option<f32>,
) -> (MockBackend, f64) {
    let mut backend = backend(untagged);
    backend.bend_volume_curve(bend);
    backend.add_app(4242, "player.exe");
    backend.connect_output(HEADSET, "Headset");
    backend.set_output_level(HEADSET, found);
    backend.set_output_enabled(HEADSET, true).unwrap();
    backend.set_output_volume(HEADSET, 100.0);
    backend.list_outputs().unwrap();
    backend.start(source).unwrap();
    lets_time_pass(&mut backend);
    if let Some(own) = own {
        backend.set_output_level(HEADSET, own);
        backend.follow_volumes();
    }
    let own_db = position_db(f64::from(own.unwrap_or(found)) * 100.0);
    let before = bend * own_db + gain_db(&backend, HEADSET);
    if own.is_some() {
        backend.stop();
        lets_time_pass(&mut backend);
        let stopped = volume(&mut backend, HEADSET).0;
        assert!((stopped - found).abs() < 0.001, "{stopped}, {source:?}");
    }
    backend.delay_volume_writes();
    if own.is_some() {
        backend.start(source).unwrap();
    }
    for picked in [HEADSET, SPEAKERS] {
        backend.set_default_output(picked);
        follow_default(&mut backend);
    }
    (backend, before)
}

/// The headphones play no louder than at `own` on a card of `bend` times S71's dB; returns how loud.
fn plays_at_most(backend: &mut MockBackend, own: f64, bend: f64, case: &str) -> f64 {
    let now = level(backend, HEADSET);
    let heard = bend * position_db(now * 100.0) + gain_db(backend, HEADSET);
    let most = bend * position_db(own * 100.0);
    assert!(
        now <= own + 0.005 && heard <= most + STEP_DB,
        "{heard} dB at {now}, not {most} at {own}, {case}"
    );
    heard
}

/// No card has S71's curve but Linux's: what Windows says a level has in dB counts, once it shows. The
/// level a card shows tells how its curve lies, but where it is full only the next one does.
// covers: S529, S499, S525
#[test]
fn on_a_card_with_its_own_curve_headphones_left_that_early_stay_where_their_user_had_them() {
    let moves: [(bool, &[f64]); 3] = [
        (false, &[0.97, 0.8, 1.0]),
        (true, &[0.97, 0.8, 1.0]),
        (true, &[0.97]),
    ];
    for (bend, found) in [(0.5, 0.9), (1.5, 0.9), (0.5, 1.0), (1.5, 1.0)] {
        for (early, moves) in moves {
            let case = format!("{bend}, found at {found}, {early}, {moves:?}");
            let source = SourceId::WholeSystem;
            let (mut backend, before) =
                headphones_left_early(&source, false, found, bend, Some(0.53));
            let reads = bend * position_db(level(&mut backend, HEADSET) * 100.0);
            let left = reads + gain_db(&backend, HEADSET);
            // Not held at the top, a known limit: a slow card steeper than S71 plays about 8 dB louder there until
            // its first write shows.
            assert!(
                found == 1.0 || left <= before + STEP_DB,
                "from {before} to {left}, {case}"
            );
            let master = backend.master_volume();
            if !early {
                lets_time_pass(&mut backend);
            }
            for to in moves {
                backend.set_master_volume(master * to);
                if !early {
                    lets_time_pass(&mut backend);
                    plays_at_most(&mut backend, 0.53, bend, &case);
                }
            }
            lets_time_pass(&mut backend);
            let heard = plays_at_most(&mut backend, 0.53, bend, &case);
            let gain = gain_db(&backend, HEADSET);
            assert!(gain > -1.0, "{gain} dB, {case}");
            let least = if moves.ends_with(&[1.0]) { 1.0 } else { 3.0 };
            assert!(
                heard < before + STEP_DB && heard > before - least,
                "from {before} to {heard}, {case}"
            );
        }
    }
}

// covers: S529, S499, S525
#[test]
fn on_such_a_card_a_master_moved_right_before_another_default_is_picked_is_never_passed_there() {
    for bend in [0.5, 1.5] {
        for early in [false, true] {
            let mut backend = backend(false);
            backend.bend_volume_curve(bend);
            backend.connect_output(HEADSET, "Headset");
            backend.set_output_enabled(HEADSET, true).unwrap();
            backend.list_outputs().unwrap();
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.set_default_output(HEADSET);
            follow_default(&mut backend);
            lets_time_pass(&mut backend);
            backend.delay_volume_writes();
            backend.set_master_volume(30.0);
            backend.set_default_output(SPEAKERS);
            follow_default(&mut backend);
            let master = backend.master_volume();
            if !early {
                lets_time_pass(&mut backend);
            }
            for to in [0.97, 0.9] {
                backend.set_master_volume(master * to);
                lets_time_pass(&mut backend);
                plays_at_most(&mut backend, 0.3, bend, &format!("{bend}, {early}"));
            }
        }
    }
}

/// Random order 395: the headphones, found at 90 %, are picked and left for the speakers at once. On a
/// card where they are found at its top, only the fold's dB is known, not its place.
// covers: S529, S502, S499
#[test]
fn headphones_picked_and_left_at_once_play_no_louder_than_before() {
    let cards = [(1.0, 0.9), (0.5, 1.0), (1.5, 1.0)];
    let scenes = ways()
        .into_iter()
        .flat_map(|way| cards.map(|card| (way.clone(), card)));
    // The curve is the system's own on Linux.
    for ((source, untagged), (bend, found)) in scenes.filter(|(way, card)| !way.1 || card.0 == 1.0)
    {
        for moved in [false, true] {
            let case = format!("{source:?}, {untagged}, {bend}, found at {found}, {moved}");
            let mut backend = backend(untagged);
            backend.bend_volume_curve(bend);
            backend.add_app(4242, "player.exe");
            backend.connect_output(HEADSET, "Headset");
            backend.set_output_level(HEADSET, found);
            backend.set_output_enabled(HEADSET, true).unwrap();
            backend.set_output_volume(HEADSET, 100.0);
            backend.list_outputs().unwrap();
            backend.delay_volume_writes();
            backend.start(&source).unwrap();
            lets_time_pass(&mut backend);
            let heard = |backend: &mut MockBackend| {
                bend * position_db(level(backend, HEADSET) * 100.0) + gain_db(backend, HEADSET)
            };
            let before = heard(&mut backend);
            for picked in [HEADSET, SPEAKERS] {
                backend.set_default_output(picked);
                follow_default(&mut backend);
            }
            if moved {
                let master = backend.master_volume();
                backend.set_master_volume(master * 0.97);
                backend.set_master_volume(master);
            }
            let mut waits = true;
            while waits {
                let now = heard(&mut backend);
                assert!(now <= before + STEP_DB, "from {before} to {now} dB, {case}");
                waits = backend.apply_late_write();
                backend.follow_volumes();
            }
            lets_time_pass(&mut backend);
            let now = heard(&mut backend);
            assert!(
                (before - now).abs() < FOLD_STEP_DB * bend.max(1.0),
                "from {before} to {now} dB, {case}"
            );
        }
    }
}

/// Random order 1476 up to its last step: the speakers become the default while they show a level from
/// before the last two written to them, and the headphones do again before those show.
// covers: S506, S525
#[test]
fn a_pick_of_speakers_that_still_show_an_older_level_turns_no_other_speaker_up() {
    let mut rounds = Rounds::new(1476);
    while rounds.steps.len() < 11 {
        rounds.step();
    }
    let last = [
        "the master to 0.28".to_owned(),
        "streams true".to_owned(),
        "the master to 0.16".to_owned(),
        format!("{SPEAKERS} is picked"),
        format!("{HEADSET} is picked"),
    ];
    assert!(rounds.steps.ends_with(&last), "{:#?}", rounds.steps);
    lets_time_pass(&mut rounds.backend);
    // Where Master at 28 on the headphones had put the others, before it went to 16.
    let desk = gain_db(&rounds.backend, DESK);
    assert!(desk <= -53.03 + STEP_DB, "{desk:.2} dB");
}

// covers: S502, S384
#[test]
fn a_default_output_that_takes_over_its_own_settings_under_a_new_id_folds_no_second_time() {
    const AGAIN: &str = "{0.0.0.00000000}.again";
    let mut backend = updated(27.0);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    let folded = level(&mut backend, SPEAKERS);
    let others = gain_db(&backend, DESK);
    backend.stop();
    backend.poll();
    // The same speakers in another port: Windows lists them under a new ID.
    backend.disconnect_output(SPEAKERS);
    backend.connect_output_as(AGAIN, "Speakers", OutputKind::BuiltIn);
    backend.set_output_level(AGAIN, folded as f32);
    backend.set_default_output(AGAIN);
    backend.list_outputs().unwrap();
    backend.move_output_settings(SPEAKERS, AGAIN).unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    near(level(&mut backend, AGAIN), folded);
    near(gain_db(&backend, DESK), others);
}

/// How the first start's fold, a stop, a replug at another level and a start
/// left the speakers and the desk.
struct Replug {
    untagged: bool,
    /// The fold shows before the plug goes, so none is lost.
    shown: bool,
    /// Between the start and the unplug, and between the unplug and the plug.
    away: [Duration; 2],
    /// From the plug back in to the start.
    starts: Duration,
    at: f64,
}

impl Replug {
    fn started(&self) -> MockBackend {
        let mut backend = updated(50.0);
        backend.read_decibels(self.untagged);
        if !self.shown {
            backend.delay_volume_writes();
        }
        backend.start(&SourceId::WholeSystem).unwrap();
        passes(&mut backend, self.away[0]);
        backend.disconnect_output(SPEAKERS);
        if !self.shown {
            // What was on its way is lost with the plug.
            backend.delay_volume_writes();
        }
        follow_default(&mut backend);
        backend.stop();
        passes(&mut backend, self.away[1]);
        plugs_in(&mut backend, self.at);
        backend.set_default_output(SPEAKERS);
        follow_default(&mut backend);
        passes(&mut backend, self.starts);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend
    }

    fn heard(&self) -> (f64, f64) {
        let mut backend = self.started();
        passes(&mut backend, Duration::from_secs(8));
        (output_db(&mut backend, SPEAKERS), gain_db(&backend, DESK))
    }
}

const REPLUG: Replug = Replug {
    untagged: true,
    shown: false,
    away: [Duration::ZERO, Duration::from_secs(1)],
    starts: Duration::from_millis(100),
    at: 1.0,
};

// covers: S502
#[test]
fn a_fold_lost_with_the_plug_and_a_start_right_after_the_replug_raise_no_speaker() {
    let (chosen, desk) = chosen_db();
    let mut wrong = Vec::new();
    for untagged in [true, false] {
        for at in [0.4, 1.0] {
            let (now, others) = Replug {
                untagged,
                at,
                ..REPLUG
            }
            .heard();
            if now - chosen > 0.8 || others - desk > 0.8 {
                wrong.push(format!(
                    "untagged {untagged}, back at {at}: {now:.2} dB, not {chosen:.2}, and the \
                     desk {others:.2}, not {desk:.2}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// covers: S502, S500
#[test]
fn a_speaker_back_at_its_folded_volume_right_before_a_start_is_followed_at_once() {
    let (_, desk) = chosen_db();
    let mut prompt = updated(50.0);
    prompt.start(&SourceId::WholeSystem).unwrap();
    let folded = level(&mut prompt, SPEAKERS);
    let by = position_db(10.0) - position_db(folded * 100.0);
    for untagged in [true, false] {
        let mut backend = Replug {
            untagged,
            at: folded,
            ..REPLUG
        }
        .started();
        let started = gain_db(&backend, DESK);
        assert!((started - desk).abs() < 0.8, "{untagged}: {started:.2} dB");
        backend.set_output_level(SPEAKERS, 0.1);
        backend.follow_volumes();
        for span in [Duration::ZERO, Duration::from_secs(1)] {
            passes(&mut backend, span);
            let others = gain_db(&backend, DESK);
            assert!(
                (others - desk - by).abs() < 0.8,
                "untagged {untagged}, {span:?} later: {others:.2} dB, not {:.2}",
                desk + by
            );
        }
        let now = output_db(&mut backend, SPEAKERS);
        assert!(
            (now - position_db(10.0)).abs() < 0.8,
            "untagged {untagged}: {now:.2} dB"
        );
    }
}

// covers: S502, S500
#[test]
fn a_start_right_after_the_replug_never_raises_a_speaker_over_a_move_before_it() {
    let (chosen, desk) = chosen_db();
    let mut prompt = updated(50.0);
    prompt.start(&SourceId::WholeSystem).unwrap();
    let folded = position_db(level(&mut prompt, SPEAKERS) * 100.0);
    let mut wrong = Vec::new();
    for slider in [10.0, 60.0] {
        let took = slider / 100.0;
        for shown in [1.0, 0.7, 0.4, took] {
            let (own, others) = if shown == took {
                let own = position_db(slider);
                (own, desk + (own - folded).min(-position_db(50.0)))
            } else {
                (chosen, desk)
            };
            let mut backend = folding(&SourceId::WholeSystem, false);
            backend.set_master_volume(slider);
            unplugs(&mut backend, Duration::from_millis(600));
            backend.stop();
            passes(&mut backend, Duration::from_secs(1));
            comes_back(&mut backend, shown, false);
            passes(&mut backend, Duration::from_millis(100));
            backend.start(&SourceId::WholeSystem).unwrap();
            for wait in [0, 300, 2000] {
                passes(&mut backend, Duration::from_millis(wait));
                let now = output_db(&mut backend, SPEAKERS) - own;
                let desk = gain_db(&backend, DESK) - others;
                if now > 0.8 || desk > 0.8 || (wait == 2000 && now.min(desk) < -0.8) {
                    wrong.push(format!(
                        "the slider at {slider}, back at {shown}, {wait} ms on: {now:+.2} dB and \
                         the desk {desk:+.2}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A room after an update with the old master at 0: an AirPlay speaker, a
/// Cast TV and a second output play beside the default one.
struct Room {
    backend: MockBackend,
    sender: FakeAirPlay,
    /// The gain the sender scales every network speaker's stream by.
    network: f64,
}

impl Room {
    fn new(untagged: bool) -> Room {
        let mut backend = updated(0.0);
        backend.read_decibels(untagged);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.8);
        backend.list_outputs().unwrap();
        let sender = FakeAirPlay::new();
        backend.set_airplay(sender.link(), None);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        sender.appear(&kitchen);
        let tv = FakeCast::default();
        tv.announce(TV, "TV", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(tv.link());
        backend.poll();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend.set_cast_enabled(TV, true).unwrap();
        Room {
            backend,
            sender,
            network: 1.0,
        }
    }

    fn start(&mut self) {
        self.backend.start(&SourceId::WholeSystem).unwrap();
    }

    /// What the AirPlay speaker, the TV and the second output play at, in dB.
    fn others(&mut self) -> [f64; 3] {
        for call in self.sender.take_calls() {
            if let Call::MasterGain(gain) = call {
                self.network = gain;
            }
        }
        let tv = self.backend.cast.as_ref().unwrap().stream_gain();
        let desk = gain_db(&self.backend, DESK);
        [20.0 * self.network.log10(), 20.0 * tv.log10(), desk]
    }

    /// Lets `ms` pass, in which no other speaker may sound.
    fn stays_silent_for(&mut self, ms: u64, case: &str) {
        for at in (0..ms).step_by(100) {
            let others = self.others();
            assert_eq!(others, [f64::NEG_INFINITY; 3], "{case}, {at} ms on");
            self.passes(100);
        }
    }

    fn passes(&mut self, ms: u64) {
        follow_default(&mut self.backend);
        self.backend.hold_ui_loop(Duration::from_millis(ms));
        self.backend.follow_volumes();
    }

    fn writes_show(&mut self) {
        while self.backend.apply_late_write() {
            self.backend.follow_volumes();
        }
    }

    /// The others come in at the level the system shows at `position`.
    fn others_play_at(&mut self, position: f64, case: &str) {
        self.writes_show();
        for _ in 0..20 {
            self.passes(100);
        }
        let db = position_db(position);
        let law = [db, db, row_db(60.0, db)];
        let others = self.others();
        for (other, law) in others.into_iter().zip(law) {
            assert!((other - law).abs() < 0.1, "{case}: {others:?}, not {law}");
        }
    }
}

/// On Linux a write shows some time after it was made and without AudioSync's
/// tag, so it counts as done at once.
// covers: S496, S502, S506
#[test]
fn a_late_write_to_0_at_the_first_start_sounds_no_other_speaker_before_the_first_move() {
    for untagged in [true, false] {
        for shows in [Some(300), Some(700), Some(3000), None] {
            let case = format!("untagged {untagged}, the write shows after {shows:?} ms");
            let mut room = Room::new(untagged);
            match shows {
                Some(_) => room.backend.delay_volume_writes(),
                None => room.backend.ignore_volume_writes(true),
            }
            room.start();
            room.stays_silent_for(shows.unwrap_or(8000), &case);
            room.writes_show();
            room.stays_silent_for(1000, &case);
            room.backend.ignore_volume_writes(false);
            room.backend.set_master_volume(30.0);
            room.others_play_at(30.0, &case);
        }
    }
}

// covers: S496, S502, S506
#[test]
fn a_default_output_changed_before_the_write_to_0_shows_sounds_no_other_speaker() {
    for untagged in [true, false] {
        for changes in [300, 700] {
            for stops in [false, true] {
                let case = format!("untagged {untagged}, changed after {changes} ms, stop {stops}");
                let mut room = Room::new(untagged);
                room.backend.delay_volume_writes();
                room.start();
                room.stays_silent_for(changes, &case);
                if stops {
                    room.backend.stop();
                }
                room.backend.set_default_output(HEADSET);
                room.passes(100);
                if stops {
                    room.start();
                }
                room.stays_silent_for(1000, &case);
                room.writes_show();
                room.stays_silent_for(1000, &case);
                room.backend.set_master_volume(30.0);
                room.others_play_at(30.0, &case);
            }
        }
    }
}

// covers: S496, S502, S506
#[test]
fn a_second_start_before_the_write_to_0_shows_sounds_no_other_speaker() {
    for untagged in [true, false] {
        for stand_in in [false, true] {
            for stops_after in [100, 700] {
                let case = format!(
                    "untagged {untagged}, stand-in {stand_in}, stopped after {stops_after} ms"
                );
                let mut room = Room::new(untagged);
                if stand_in {
                    with_stand_in(&mut room.backend);
                }
                room.backend.delay_volume_writes();
                room.start();
                room.stays_silent_for(stops_after, &case);
                room.backend.stop();
                room.passes(100);
                room.start();
                room.stays_silent_for(2000, &case);
                room.writes_show();
                room.stays_silent_for(1000, &case);
                room.backend.set_master_volume(30.0);
                room.others_play_at(30.0, &case);
            }
        }
    }
}

/// The silent output takes the default's place just after the start, or the
/// default output drops out behind it for a moment.
// covers: S496, S502, S506
#[test]
fn a_stand_in_or_a_plug_before_the_write_to_0_shows_sounds_no_other_speaker() {
    for untagged in [true, false] {
        for unplugs in [false, true] {
            let case = format!("untagged {untagged}, unplugs {unplugs}");
            let mut room = Room::new(untagged);
            if unplugs {
                with_stand_in(&mut room.backend);
            }
            room.backend.delay_volume_writes();
            room.start();
            room.stays_silent_for(100, &case);
            if unplugs {
                room.backend.disconnect_output(SPEAKERS);
                room.passes(100);
                let speakers = OutputKind::BuiltIn;
                room.backend
                    .connect_output_as(SPEAKERS, "Speakers", speakers);
                room.backend.set_output_level(SPEAKERS, 0.7);
            } else {
                with_stand_in(&mut room.backend);
            }
            room.stays_silent_for(2000, &case);
            room.writes_show();
            room.stays_silent_for(500, &case);
            room.backend.set_master_volume(30.0);
            room.others_play_at(30.0, &case);
        }
    }
}

// covers: S502, S506
#[test]
fn a_kill_after_a_new_default_outputs_write_showed_keeps_the_other_speakers_silent() {
    for untagged in [true, false] {
        let mut backend = updated(0.0);
        let rounds = |backend: &mut MockBackend| {
            backend.read_decibels(untagged);
            backend.round_volume_writes(HEADSET, STEP_DB);
        };
        rounds(&mut backend);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.8);
        backend.set_output_volume(HEADSET, 60.0);
        backend.set_output_enabled(HEADSET, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        let disk = save_folds_on(&mut backend);
        backend.set_default_output(HEADSET);
        follow_default(&mut backend);
        let saved = disk.lock().unwrap().take();
        assert!(level(&mut backend, HEADSET) < 0.7, "the write showed");
        let saved = saved.expect("the fold is saved at once");
        let mut next = relaunched(&mut backend, HEADSET, Some(saved));
        rounds(&mut next);
        next.set_output_enabled(HEADSET, true).unwrap();
        next.list_outputs().unwrap();
        next.start(&SourceId::WholeSystem).unwrap();
        for _ in 0..100 {
            follow_default(&mut next);
            assert_eq!(gain_db(&next, DESK), f64::NEG_INFINITY);
            assert_eq!(next.policy.master(), 0.0);
            next.hold_ui_loop(Duration::from_millis(100));
            next.follow_volumes();
        }
        next.set_master_volume(30.0);
        let (desk, law) = (gain_db(&next, DESK), row_db(60.0, position_db(30.0)));
        assert!((desk - law).abs() <= STEP_DB, "{desk}, not {law}");
    }
}

// covers: S502, S506
#[test]
fn a_move_or_unmute_before_the_write_to_0_shows_brings_the_other_speakers_in() {
    for untagged in [true, false] {
        let case = format!("untagged {untagged}");
        let started = |muted: bool| {
            let mut room = Room::new(untagged);
            room.backend.mute_output(SPEAKERS, muted);
            room.backend.ignore_volume_writes(true);
            room.start();
            room.stays_silent_for(300, &case);
            room
        };
        let mut room = started(false);
        room.backend.ignore_volume_writes(false);
        room.backend.set_master_volume(30.0);
        room.others_play_at(30.0, &format!("{case}, moved in AudioSync"));
        let mut room = started(false);
        room.backend.set_output_level(SPEAKERS, 0.5);
        room.others_play_at(50.0, &format!("{case}, moved in the system"));
        let mut room = started(true);
        room.backend.mute_output(SPEAKERS, false);
        room.others_play_at(70.0, &format!("{case}, unmuted"));
        for stand_in in [false, true] {
            let mut room = Room::new(untagged);
            if stand_in {
                with_stand_in(&mut room.backend);
            }
            room.backend.ignore_volume_writes(true);
            room.start();
            room.stays_silent_for(300, &case);
            room.backend.stop();
            room.passes(100);
            room.backend.ignore_volume_writes(false);
            room.backend.set_master_volume(50.0);
            room.start();
            let case = format!("{case}, moved between two starts, stand-in {stand_in}");
            room.others_play_at(50.0, &case);
        }
    }
}

/// `count` orders on one system from an update with the old master at 0, each
/// up to the first volume move or unmute.
fn orders_from_an_old_master_of_0(untagged: bool, count: u64) {
    let (next, judged) = (std::sync::atomic::AtomicU64::new(0), Mutex::new(Vec::new()));
    let orders = || {
        loop {
            let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if seed >= count {
                return;
            }
            let mut walk = Walk::from_zero(seed, untagged);
            let steps = std::panic::AssertUnwindSafe(|| {
                for _ in 0..40 {
                    if walk.untouched() {
                        walk.step();
                    }
                }
            });
            let stopped = std::panic::catch_unwind(steps).is_err();
            let over = walk.zero.take().unwrap().over;
            if stopped || !over.is_empty() {
                judged
                    .lock()
                    .unwrap()
                    .push((walk.steps, seed, over, stopped));
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(orders);
        }
    });
    let mut judged = judged.into_inner().unwrap();
    judged.sort_by_key(|(steps, seed, ..)| (steps.len(), *seed));
    let mut causes = BTreeMap::<Cause, (usize, f64, Duration)>::new();
    let mut red = 0;
    for (steps, seed, over, stopped) in &judged {
        for (cause, over) in over {
            let none = (0, f64::NEG_INFINITY, Duration::ZERO);
            let (orders, most, longest) = causes.entry(*cause).or_insert(none);
            *orders += 1;
            *most = most.max(over.most);
            *longest = over.lasted.max(*longest);
        }
        if *stopped || over.keys().any(|cause| cause.is_red()) {
            red += 1;
            if red <= 8 {
                for (cause, over) in over {
                    let (first, most, lasted) = (&over.first, over.most, over.lasted);
                    eprintln!("{cause:?}: {first:?}, {most:.1} dB at most, for {lasted:?}");
                }
                eprintln!("seed {seed}, stopped {stopped}: {steps:#?}");
            }
        }
    }
    eprintln!(
        "{count} orders from an old master of 0, untagged {untagged}: {red} red; the orders above \
         the law by cause, with the most dB and the longest time: {causes:#?}"
    );
    assert_eq!(red, 0, "of {count} orders, untagged {untagged}");
}

// covers: S496, S500, S502, S506
#[test]
fn after_an_old_master_of_0_no_order_sounds_another_speaker_before_the_first_move() {
    for untagged in [true, false] {
        orders_from_an_old_master_of_0(untagged, 2000);
    }
}

#[test]
#[ignore = "20,000 orders on each system take minutes"]
fn after_an_old_master_of_0_no_order_of_20000_sounds_another_speaker_before_the_first_move() {
    for untagged in [true, false] {
        orders_from_an_old_master_of_0(untagged, 20_000);
    }
}
