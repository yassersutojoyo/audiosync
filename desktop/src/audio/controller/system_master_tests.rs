//! The master as the default output's system volume, over the mock driver
//! and the default-output fakes.

use audiosync_core::policy::system_volume::{master_for_gain, position_db};
use audiosync_core::volume::gain_for_position;
use std::sync::Arc;

use crate::audio::backend::{AudioBackend, BackendError, OutputKind, SourceId};
use crate::audio::default_output::tests::{CABLE, Calls, Fake, SPEAKERS, Shared, Store};
use crate::audio::mock::{MockBackend, VolumeWrite};
use crate::audio::outputs::{DeviceTraits, form_factor};
use crate::audio::system_master::{MasterNotice, MasterSilence, StoredMaster};
use crate::audio::test_cells::SyncRefCell;

const DESK: &str = "desk";
const HEADSET: &str = "{0.0.0.00000000}.headset";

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
    assert_eq!(
        backend.stored_master(),
        Some(StoredMaster::default()),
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

/// Headphones go into the speakers' jack: the same output with another form
/// factor.
fn plug_into_the_jack(backend: &mut MockBackend) {
    backend.set_output_traits(
        SPEAKERS,
        DeviceTraits {
            form_factor: Some(form_factor::HEADPHONES),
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
            backend.set_output_traits(
                SPEAKERS,
                DeviceTraits {
                    form_factor: Some(form_factor::SPEAKERS),
                    ..DeviceTraits::default()
                },
            );
            let _fakes = stand_in.then(|| with_stand_in(&mut backend));
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            backend.set_master_volume(50.0);
            backend.follow_volumes();
            let heard = gain_db(&backend, DESK);
            if volume_first {
                backend.set_output_level(SPEAKERS, 0.9);
                backend.follow_volumes();
                plug_into_the_jack(&mut backend);
            } else {
                plug_into_the_jack(&mut backend);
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
    plug_into_the_jack(&mut backend);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.set_master_volume(50.0);
    let heard = gain_db(&backend, DESK);
    backend.stop();
    backend.set_output_traits(
        SPEAKERS,
        DeviceTraits {
            form_factor: Some(form_factor::SPEAKERS),
            ..DeviceTraits::default()
        },
    );
    backend.set_output_level(SPEAKERS, 0.9);
    backend.poll();
    backend.start(&SourceId::WholeSystem).unwrap();
    near(gain_db(&backend, DESK), heard);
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
