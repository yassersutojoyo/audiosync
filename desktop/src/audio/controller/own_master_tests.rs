//! The master as AudioSync's own level (S521 to S525), over the mock driver,
//! the default output's fakes and a fake AirPlay speaker.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use audiosync_airplay::sender::SpeakerState;
use audiosync_core::volume::gain_for_position;

use super::*;
use crate::audio::airplay::tests::{FakeAirPlay, OPEN_TXT, device, id_of};
use crate::audio::app_output::tests as app_fakes;
use crate::audio::app_output::{AppEndpoints, AppRecord, Previous, render_interface};
use crate::audio::backend::OutputKind;
use crate::audio::cast::tests::{FakeCast, KITCHEN};
use crate::audio::default_output::tests::{
    CABLE, Calls, Fake, SPEAKERS, Shared, Store, the_record,
};
use crate::audio::mock::{MockBackend, VolumeWrite};
use crate::audio::test_cells::SyncRefCell;

const DESK: &str = "desk";
const HEADSET: &str = "{0.0.0.00000000}.headset";
const MASTER: f64 = 55.0;
/// The computer's volume, the desk output's and the silent output's.
const FOUND: [f32; 3] = [0.3, 0.8, 0.45];
const OUTPUTS: [&str; 3] = [SPEAKERS, DESK, CABLE];
/// The fake sender's L.
const L: Duration = Duration::from_millis(1750);

/// The speakers (the default), a desk output and the silent cable, with a file
/// of 0.9.4's at [`MASTER`]; `on` are on at row 60.
fn backend(on: &[&str]) -> MockBackend {
    launched_with(LocalVolumes::default(), on)
}

fn launched_with(volumes: LocalVolumes, on: &[&str]) -> MockBackend {
    let mut backend = MockBackend::empty();
    backend.set_local_volumes(volumes);
    backend.set_stored_master(None);
    backend.restore_in_app_master(MASTER);
    backend.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
    backend.connect_output(DESK, "Desk");
    backend.connect_output_as(CABLE, "Cable", OutputKind::Virtual);
    backend.read_decibels(false);
    backend.set_default_output(SPEAKERS);
    for (id, level) in OUTPUTS.into_iter().zip(FOUND) {
        backend.set_output_level(id, level);
    }
    for id in on {
        backend.set_output_enabled(id, true).unwrap();
    }
    backend.list_outputs().unwrap();
    backend
}

fn with_switch(backend: &mut MockBackend) -> Shared<Fake> {
    let calls = Calls::default();
    let fake = Shared(Arc::new(SyncRefCell::new(Fake::new(&calls))));
    let store = Shared(Arc::new(SyncRefCell::new(Store::new(&calls))));
    backend.set_default_switch(Box::new(fake.clone()), Box::new(store));
    fake
}

fn streams(backend: &mut MockBackend) {
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
}

fn console(fake: &Shared<Fake>) -> Option<String> {
    fake.0.borrow().console.clone()
}

fn levels(backend: &mut MockBackend) -> [f32; 3] {
    OUTPUTS.map(|id| backend.driver_mut().endpoint_volume(id).unwrap().level)
}

fn gain(backend: &MockBackend, id: &str) -> f32 {
    backend.session.as_ref().unwrap().outputs[id].gain.get()
}

/// Every output that is on plays at row 60 under `master`.
#[track_caller]
fn plays_at(backend: &MockBackend, on: &[&str], master: f64) {
    let wanted = gain_for_position(60.0) * gain_for_position(master);
    for id in on {
        let gain = f64::from(gain(backend, id));
        assert!((gain - wanted).abs() < 1e-4, "{id}: {gain}, not {wanted}");
    }
    assert!((backend.master_volume() - master).abs() < 1e-9);
}

// covers: S521
#[test]
fn a_computer_muted_or_at_0_before_a_start_silences_no_other_speaker() {
    for muted in [true, false] {
        for on in [&[DESK][..], &[SPEAKERS, DESK]] {
            let mut backend = backend(on);
            if muted {
                backend.mute_output(SPEAKERS, true);
            } else {
                backend.set_output_level(SPEAKERS, 0.0);
            }
            with_switch(&mut backend);
            streams(&mut backend);
            plays_at(&backend, on, MASTER);
        }
    }
}

// covers: S523
#[test]
fn the_first_start_after_an_update_from_0_9_4_changes_no_volume_row_or_master() {
    let mut backend = backend(&[SPEAKERS, DESK]);
    with_switch(&mut backend);
    let before = backend.volume_record().writes();
    streams(&mut backend);
    plays_at(&backend, &[SPEAKERS, DESK], MASTER);
    assert_eq!(levels(&mut backend), FOUND);
    assert_eq!(backend.volume_record().writes(), before);
    for id in [SPEAKERS, DESK] {
        assert_eq!(backend.policy.settings(id).volume, 60.0);
    }
    assert!(backend.take_row_folds().is_empty());
    assert_eq!(backend.in_app_master(), MASTER);
    assert_eq!(backend.stored_master(), None);
}

// covers: S521
#[test]
fn the_computers_volume_moved_while_streaming_moves_no_speaker_and_no_master() {
    for untagged in [false, true] {
        for moved in [SPEAKERS, CABLE] {
            let mut backend = backend(&[DESK]);
            backend.read_decibels(untagged);
            with_switch(&mut backend);
            streams(&mut backend);
            for level in [0.05, 0.9, 0.0] {
                backend.set_output_level(moved, level);
                backend.follow_volumes();
                backend.poll();
                plays_at(&backend, &[DESK], MASTER);
                let now = levels(&mut backend);
                for ((id, now), found) in OUTPUTS.into_iter().zip(now).zip(FOUND) {
                    let wanted = if id == moved { level } else { found };
                    assert!((now - wanted).abs() < 1e-6, "{id}: {now}, not {wanted}");
                }
            }
            backend.mute_output(moved, true);
            backend.follow_volumes();
            plays_at(&backend, &[DESK], MASTER);
        }
    }
}

// covers: S521
#[test]
fn master_moves_every_speaker_and_no_volume_of_the_computer() {
    let mut backend = backend(&[SPEAKERS, DESK]);
    with_switch(&mut backend);
    streams(&mut backend);
    for master in [100.0, 20.0, 0.0, 55.0] {
        backend.set_master_volume(master);
        backend.poll();
        plays_at(&backend, &[SPEAKERS, DESK], master);
        assert_eq!(levels(&mut backend), FOUND);
    }
}

// covers: S521
#[test]
fn an_output_that_comes_back_at_another_volume_moves_no_other_speaker() {
    let mut backend = backend(&[DESK]);
    with_switch(&mut backend);
    streams(&mut backend);
    for level in [1.0, 0.1] {
        backend.disconnect_output(SPEAKERS);
        backend.poll();
        plays_at(&backend, &[DESK], MASTER);
        backend.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
        backend.set_default_output(SPEAKERS);
        backend.set_output_level(SPEAKERS, level);
        backend.poll();
        backend.follow_volumes();
        plays_at(&backend, &[DESK], MASTER);
    }
}

// covers: S522
#[test]
fn the_only_speaker_dropping_out_is_silence_until_it_is_heard_again() {
    let mut backend = backend(&[]);
    let fake = with_switch(&mut backend);
    let sender = FakeAirPlay::new();
    backend.set_airplay(sender.link(), None);
    let den = device(1, "Den", OPEN_TXT);
    sender.appear(&den);
    backend.poll();
    streams(&mut backend);
    assert_eq!(console(&fake).as_deref(), Some(SPEAKERS), "no speaker on");
    backend.set_airplay_enabled(&id_of(&den), true).unwrap();
    assert_eq!(console(&fake).as_deref(), Some(CABLE), "on");
    let den_is = |backend: &mut MockBackend, state| {
        sender.state(&den, state);
        backend.poll();
    };
    den_is(&mut backend, SpeakerState::Connecting);
    den_is(&mut backend, SpeakerState::Playing);
    backend.hold_ui_loop(L);
    backend.poll();
    assert_eq!(console(&fake).as_deref(), Some(CABLE), "heard");
    for state in [
        SpeakerState::Unannounced,
        SpeakerState::Connecting,
        SpeakerState::Playing,
    ] {
        den_is(&mut backend, state);
        backend.default_checked = None;
        backend.poll();
        assert_eq!(console(&fake).as_deref(), Some(CABLE), "{state:?}");
    }
    backend.hold_ui_loop(L);
    backend.poll();
    assert_eq!(console(&fake).as_deref(), Some(CABLE));
}

// covers: S522
#[test]
fn the_only_local_speaker_held_is_silence_and_an_unplugged_one_gives_the_computer_back() {
    for held in [false, true] {
        let mut backend = backend(&[DESK]);
        let fake = with_switch(&mut backend);
        streams(&mut backend);
        assert_eq!(console(&fake).as_deref(), Some(CABLE));
        if held {
            backend.fail_output(DESK, Some(BackendError::DeviceBusy));
            backend.end_renderer(DESK);
        } else {
            backend.disconnect_output(DESK);
        }
        for _ in 0..3 {
            backend.default_checked = None;
            backend.poll();
            assert!(backend.playing_ids().is_empty());
            let default = if held { CABLE } else { SPEAKERS };
            assert_eq!(console(&fake).as_deref(), Some(default), "held {held}");
            assert_eq!(backend.own_output_plays(), !held);
        }
        if held {
            backend.fail_output(DESK, None);
        } else {
            backend.connect_output(DESK, "Desk");
        }
        for _ in 0..=BUSY_RETRY_POLLS {
            backend.poll();
        }
        assert_eq!(backend.playing_ids(), [DESK]);
        assert_eq!(console(&fake).as_deref(), Some(CABLE));
        plays_at(&backend, &[DESK], MASTER);
    }
}

/// The volume keys and the sound go back with the notice of the unplugged
/// output, not at the next poll.
// covers: S522
#[test]
fn the_computer_plays_again_as_soon_as_the_last_speaker_is_told_unplugged() {
    let mut backend = backend(&[DESK]);
    let fake = with_switch(&mut backend);
    streams(&mut backend);
    backend.disconnect_output(DESK);
    backend.follow_outputs();
    assert!(backend.own_output_plays());
    assert_eq!(console(&fake).as_deref(), Some(SPEAKERS));
}

// covers: S522
#[test]
fn a_start_with_a_speaker_on_that_is_away_or_held_is_silence_until_it_plays() {
    for network in [true, false] {
        let mut backend = backend(&[]);
        let fake = with_switch(&mut backend);
        let sender = FakeAirPlay::new();
        backend.set_airplay(sender.link(), None);
        let den = device(1, "Den", OPEN_TXT);
        sender.appear(&den);
        backend.poll();
        if network {
            backend.set_airplay_enabled(&id_of(&den), true).unwrap();
            sender.gone(&den);
        } else {
            backend.set_output_enabled(DESK, true).unwrap();
            backend.fail_output(DESK, Some(BackendError::DeviceBusy));
        }
        backend.poll();
        streams(&mut backend);
        for _ in 0..3 {
            backend.default_checked = None;
            backend.poll();
            assert_eq!(console(&fake).as_deref(), Some(CABLE), "{network}");
            assert!(!backend.own_output_plays());
        }
        if network {
            sender.appear(&den);
            backend.poll();
            sender.state(&den, SpeakerState::Playing);
            backend.poll();
            backend.hold_ui_loop(L);
        } else {
            backend.fail_output(DESK, None);
        }
        for _ in 0..=BUSY_RETRY_POLLS {
            backend.poll();
        }
        assert_eq!(console(&fake).as_deref(), Some(CABLE));
        if !network {
            plays_at(&backend, &[DESK], MASTER);
        }
    }
}

/// As 0.9.4 did: one that is listed, or a network speaker, is enough.
// covers: S522
#[test]
fn several_speakers_that_cant_play_are_silence_unless_all_are_unplugged() {
    for (unplugged, held, away, silent) in [
        (&[DESK][..], None, true, true),
        (&[SPEAKERS][..], Some(DESK), false, true),
        (&[SPEAKERS, DESK][..], None, false, false),
    ] {
        for before_the_start in [true, false] {
            let mut backend = backend(unplugged);
            let fake = with_switch(&mut backend);
            let sender = FakeAirPlay::new();
            backend.set_airplay(sender.link(), None);
            let den = device(1, "Den", OPEN_TXT);
            sender.appear(&den);
            backend.poll();
            if away {
                backend.set_airplay_enabled(&id_of(&den), true).unwrap();
                sender.gone(&den);
            }
            if let Some(held) = held {
                backend.set_output_enabled(held, true).unwrap();
                backend.fail_output(held, Some(BackendError::DeviceBusy));
            }
            if !before_the_start {
                streams(&mut backend);
            }
            for id in unplugged {
                backend.disconnect_output(id);
            }
            backend.poll();
            if before_the_start {
                streams(&mut backend);
            }
            backend.default_checked = None;
            backend.poll();
            let default = if silent { CABLE } else { SPEAKERS };
            assert_eq!(console(&fake).as_deref(), Some(default), "{unplugged:?}");
            assert_eq!(backend.own_output_plays(), !silent);
        }
    }
}

// covers: S472, S522
#[test]
fn the_computer_comes_back_at_its_own_volume_when_the_last_speaker_is_unplugged() {
    for played in [false, true] {
        let (mut backend, fake, seen) = remembering();
        backend.set_output_enabled(DESK, true).unwrap();
        if played {
            backend.set_output_enabled(SPEAKERS, true).unwrap();
            backend.poll();
            assert!((levels(&mut backend)[0] - 0.8).abs() < 1e-6);
            backend.set_output_enabled(SPEAKERS, false).unwrap();
        }
        assert_eq!(console(&fake).as_deref(), Some(CABLE));
        seen.borrow_mut().clear();
        backend.disconnect_output(DESK);
        for _ in 0..10 {
            backend.poll();
        }
        assert_eq!(console(&fake).as_deref(), Some(SPEAKERS));
        let now = backend.driver_mut().endpoint_volume(SPEAKERS).unwrap();
        assert_eq!(now.level, FOUND[0]);
        let writes = seen.borrow()[0].clone();
        let last = writes.iter().rev().find_map(|write| match write {
            VolumeWrite::Level { id, level } if id == SPEAKERS => Some(*level),
            _ => None,
        });
        let back = played.then_some(FOUND[0]);
        assert_eq!(last, back, "before the original sound");
    }
}

/// One speaker goes off as another goes on, as at a preset's recall, with no
/// poll in between.
// covers: S522
#[test]
fn a_change_from_one_speaker_to_another_never_starts_the_computer() {
    let mut backend = backend(&[DESK]);
    let fake = with_switch(&mut backend);
    let sender = FakeAirPlay::new();
    backend.set_airplay(sender.link(), None);
    let den = device(1, "Den", OPEN_TXT);
    sender.appear(&den);
    backend.poll();
    streams(&mut backend);
    backend.set_output_enabled(DESK, false).unwrap();
    backend.set_airplay_enabled(&id_of(&den), true).unwrap();
    for _ in 0..3 {
        backend.default_checked = None;
        backend.poll();
        assert_eq!(console(&fake).as_deref(), Some(CABLE));
    }
}

// covers: S472, S491, S524
#[test]
fn the_default_outputs_own_volume_is_back_before_the_original_sound_at_a_stop() {
    let mut backend = backend(&[SPEAKERS]);
    let calls = Calls::default();
    let fake = Shared(Arc::new(SyncRefCell::new(Fake::new(&calls))));
    let store = Shared(Arc::new(SyncRefCell::new(Store::new(&calls))));
    let seen = Arc::new(SyncRefCell::new(Vec::new()));
    let endpoints = super::tests::LevelsSeen {
        fake: fake.clone(),
        record: backend.volume_record(),
        seen: Arc::clone(&seen),
    };
    backend.set_default_switch(Box::new(endpoints), Box::new(store));
    streams(&mut backend);
    backend.set_output_level(SPEAKERS, 0.6);
    backend.poll();
    backend.stop();
    for _ in 0..10 {
        backend.poll();
    }
    assert_eq!(console(&fake).as_deref(), Some(SPEAKERS));
    let found = VolumeWrite::Level {
        id: SPEAKERS.to_owned(),
        level: FOUND[0],
    };
    let before_the_sound = seen.borrow().last().cloned().unwrap_or_default();
    assert!(before_the_sound.contains(&found), "{before_the_sound:?}");
    assert_eq!(levels(&mut backend), FOUND);
}

// covers: S472, S524
#[test]
fn the_default_outputs_own_volume_goes_back_at_the_launch_after_a_crash() {
    let mut backend = MockBackend::empty();
    backend.set_stored_master(None);
    backend.set_local_volumes(LocalVolumes {
        remembered: BTreeMap::from([(SPEAKERS.to_owned(), 0.6)]),
        found: BTreeMap::from([(SPEAKERS.to_owned(), 0.18)]),
        ..LocalVolumes::default()
    });
    backend.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
    backend.set_default_output(SPEAKERS);
    backend.set_output_level(SPEAKERS, 0.6);
    backend.list_outputs().unwrap();
    let now = backend.driver_mut().endpoint_volume(SPEAKERS).unwrap();
    assert!((now.level - 0.18).abs() < 1e-6, "{}", now.level);
}

// covers: S521
#[test]
fn headphones_picked_while_streaming_move_no_other_speaker() {
    let mut backend = backend(&[DESK]);
    let fake = with_switch(&mut backend);
    streams(&mut backend);
    backend.connect_output(HEADSET, "Headset");
    backend.set_output_level(HEADSET, 1.0);
    backend.set_default_output(HEADSET);
    fake.0.borrow_mut().console = Some(HEADSET.to_owned());
    fake.0.borrow_mut().multimedia = Some(HEADSET.to_owned());
    for _ in 0..2 {
        backend.default_checked = None;
        backend.poll();
    }
    plays_at(&backend, &[DESK], MASTER);
    assert_eq!(levels(&mut backend), FOUND);
}

/// The level writes made before each move of the default.
type WritesBefore = Arc<SyncRefCell<Vec<Vec<VolumeWrite>>>>;

/// The speakers and the desk output off and at the levels AudioSync left them
/// at, each remembered at 80% and 50%, with the switch noting the writes made
/// before each move of the default.
fn remembering() -> (MockBackend, Shared<Fake>, WritesBefore) {
    let mut backend = backend(&[]);
    backend.set_local_volumes(LocalVolumes {
        remembered: BTreeMap::from([(SPEAKERS.to_owned(), 0.8), (DESK.to_owned(), 0.5)]),
        left: BTreeMap::from([
            (SPEAKERS.to_owned(), f64::from(FOUND[0])),
            (DESK.to_owned(), f64::from(FOUND[1])),
        ]),
        ..LocalVolumes::default()
    });
    let calls = Calls::default();
    let fake = Shared(Arc::new(SyncRefCell::new(Fake::new(&calls))));
    let store = Shared(Arc::new(SyncRefCell::new(Store::new(&calls))));
    let seen = Arc::new(SyncRefCell::new(Vec::new()));
    let endpoints = super::tests::LevelsSeen {
        fake: fake.clone(),
        record: backend.volume_record(),
        seen: Arc::clone(&seen),
    };
    backend.set_default_switch(Box::new(endpoints), Box::new(store));
    streams(&mut backend);
    (backend, fake, seen)
}

// covers: S472, S524
#[test]
fn the_default_outputs_remembered_volume_goes_on_only_after_the_original_sound_left_it() {
    for busy in [false, true] {
        let (mut backend, fake, seen) = remembering();
        if busy {
            backend.fail_output(SPEAKERS, Some(BackendError::DeviceBusy));
        }
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        assert_eq!(console(&fake).as_deref(), Some(CABLE));
        assert!(!backend.own_output_plays(), "the keys are AudioSync's");
        let first = seen.borrow().first().cloned();
        assert_eq!(first, Some(Vec::new()), "nothing set before the move");
        backend.fail_output(SPEAKERS, None);
        for _ in 0..10 {
            backend.poll();
        }
        assert!((levels(&mut backend)[0] - 0.8).abs() < 1e-6, "busy: {busy}");
        backend.stop();
        for _ in 0..10 {
            backend.poll();
        }
        assert_eq!(levels(&mut backend), FOUND, "busy: {busy}");
    }
}

// covers: S472, S524
#[test]
fn a_busy_outputs_remembered_volume_leaves_the_found_one_at_a_stop_and_a_change_of_the_default() {
    for changes in [false, true] {
        let (mut backend, fake, _) = remembering();
        backend.fail_output(SPEAKERS, Some(BackendError::DeviceBusy));
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        backend.poll();
        if changes {
            backend.set_default_output(DESK);
            fake.0.borrow_mut().console = Some(DESK.to_owned());
            fake.0.borrow_mut().multimedia = Some(DESK.to_owned());
            backend.poll();
        }
        backend.stop();
        for _ in 0..10 {
            backend.poll();
        }
        assert_eq!(levels(&mut backend), FOUND, "changes: {changes}");
        let kept = backend.local_volumes();
        assert!((kept.remembered[SPEAKERS] - 0.8).abs() < 1e-6);
        assert_eq!(kept.found.get(SPEAKERS), None);
    }
}

// covers: S472, S524
#[test]
fn a_volume_the_user_sets_while_the_output_is_busy_stays() {
    let (mut backend, _, _) = remembering();
    backend.fail_output(SPEAKERS, Some(BackendError::DeviceBusy));
    backend.set_output_enabled(SPEAKERS, true).unwrap();
    backend.poll();
    backend.set_output_level(SPEAKERS, 0.4);
    backend.poll();
    backend.fail_output(SPEAKERS, None);
    for _ in 0..10 {
        backend.poll();
    }
    assert!((levels(&mut backend)[0] - 0.4).abs() < 1e-6);
}

// covers: S472, S524
#[test]
fn a_volume_turned_down_right_before_a_speaker_is_switched_on_stays() {
    let (mut backend, fake, _) = remembering();
    backend.set_output_level(SPEAKERS, 0.2);
    backend.set_output_enabled(SPEAKERS, true).unwrap();
    assert_eq!(console(&fake).as_deref(), Some(CABLE));
    assert!((levels(&mut backend)[0] - 0.2).abs() < 1e-6);
    let kept = backend.local_volumes().remembered[SPEAKERS];
    assert!((kept - 0.2).abs() < 1e-6, "{kept}");
    backend.stop();
    for _ in 0..10 {
        backend.poll();
    }
    assert_eq!(levels(&mut backend), [0.2, FOUND[1], FOUND[2]]);
}

/// AudioSync's own level of 0.9 never stays behind, only the one the user
/// left the computer at.
// covers: S472, S524
#[test]
fn a_volume_the_user_sets_while_the_computer_plays_is_the_one_it_is_left_at() {
    let play_on = |remembered: bool| {
        if remembered {
            return remembering().0;
        }
        let mut backend = backend(&[]);
        with_switch(&mut backend);
        streams(&mut backend);
        backend
    };
    for (remembered, heard, killed) in (0..8).map(|bits| {
        let bit = |place: u32| (bits >> place) & 1 == 1;
        (bit(0), bit(1), bit(2))
    }) {
        for moves in [[0.25, 0.2], [0.5, 0.6]] {
            let mut backend = play_on(remembered);
            for level in moves {
                backend.set_output_level(SPEAKERS, level);
                backend.poll();
            }
            if heard {
                backend.set_output_enabled(SPEAKERS, true).unwrap();
                backend.poll();
                assert_eq!(levels(&mut backend)[0], moves[1]);
                backend.set_output_level(SPEAKERS, 0.9);
                backend.poll();
            }
            if killed {
                let level = levels(&mut backend)[0];
                let stored = backend.local_volumes();
                backend = MockBackend::empty();
                backend.set_stored_master(None);
                backend.set_local_volumes(stored);
                backend.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
                backend.set_output_level(SPEAKERS, level);
                backend.list_outputs().unwrap();
            } else {
                backend.stop();
                for _ in 0..10 {
                    backend.poll();
                }
            }
            let left = backend.driver_mut().endpoint_volume(SPEAKERS).unwrap();
            assert_eq!(
                left.level, moves[1],
                "remembered {remembered}, heard {heard}, killed {killed}"
            );
        }
    }
}

// covers: S472
#[test]
fn another_outputs_remembered_volume_goes_on_at_once() {
    let (mut backend, _, _) = remembering();
    backend.fail_output(DESK, Some(BackendError::DeviceBusy));
    backend.set_output_enabled(DESK, true).unwrap();
    let [speakers, desk, _] = levels(&mut backend);
    assert!((desk - 0.5).abs() < 1e-6 && speakers == FOUND[0], "{desk}");
}

/// During the fade of `ends`, the user moves output `id` to `to`, `after` ms
/// in: the level it is left at.
fn left_after_a_move_in_the_fade(
    backend: &mut MockBackend,
    id: &str,
    (after, to): (u64, f32),
    ends: impl Fn(&mut MockBackend),
) -> f32 {
    backend.driver().hold_fades(true);
    ends(backend);
    assert!(!backend.retiring.is_empty(), "still fading");
    std::thread::sleep(Duration::from_millis(after));
    backend.set_output_level(id, to);
    backend.poll();
    backend.driver().hold_fades(false);
    while !backend.retiring.is_empty() {
        std::thread::sleep(Duration::from_millis(5));
        backend.poll();
    }
    backend.driver_mut().endpoint_volume(id).unwrap().level
}

const MOVES_IN_THE_FADE: [(u64, f32); 7] = [
    (20, 0.1),
    (20, 0.9),
    (100, 0.1),
    (100, 0.9),
    (380, 0.1),
    (380, 0.9),
    (500, 0.5375),
];

/// The user sets the computer to 0.6 while it plays by itself; then a TV and
/// its speakers are switched on, and those are `heard`, or busy.
fn set_before_the_speakers_play(heard: bool) -> MockBackend {
    let mut backend = backend(&[]);
    with_switch(&mut backend);
    let cast = FakeCast::default();
    cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
    backend.set_cast(cast.link());
    backend.poll();
    streams(&mut backend);
    backend.set_output_level(SPEAKERS, 0.6);
    backend.poll();
    backend.set_cast_enabled(KITCHEN, true).unwrap();
    backend.fail_output(SPEAKERS, Some(BackendError::DeviceBusy));
    backend.set_output_enabled(SPEAKERS, true).unwrap();
    backend.poll();
    if heard {
        backend.fail_output(SPEAKERS, None);
        for _ in 0..=BUSY_RETRY_POLLS {
            backend.poll();
        }
    }
    assert_eq!(!backend.playing_ids().is_empty(), heard);
    assert_eq!(levels(&mut backend)[0], 0.6);
    backend
}

/// As in 0.9.4, which puts the found volume back once no output fades (its
/// device_volume.rs:354).
// covers: S472, S524
#[test]
fn a_move_right_after_a_stop_before_a_speaker_was_heard_gives_way() {
    for step in MOVES_IN_THE_FADE {
        let mut backend = set_before_the_speakers_play(false);
        let left = left_after_a_move_in_the_fade(&mut backend, SPEAKERS, step, |b| b.stop());
        assert_eq!(left, 0.6, "{step:?}");
    }
}

/// As in 0.9.4 (its device_volume.rs:354).
// covers: S472, S524
#[test]
fn a_move_right_after_a_stop_or_a_switch_off_gives_way_where_nothing_was_set() {
    for step in MOVES_IN_THE_FADE {
        for switched_off in [false, true] {
            let mut backend = set_before_the_speakers_play(true);
            let left = left_after_a_move_in_the_fade(&mut backend, SPEAKERS, step, |b| {
                if switched_off {
                    b.set_output_enabled(SPEAKERS, false).unwrap();
                } else {
                    b.stop();
                }
            });
            assert_eq!(left, 0.6, "{step:?}, switched off: {switched_off}");
        }
    }
}

/// As in 0.9.4: the user changed the volume during the session, or AudioSync
/// set it at the start, also where the user then moved it back.
// covers: S472
#[test]
fn a_move_right_after_a_stop_gives_way_where_the_volume_was_changed_or_set() {
    for (remembered, during) in [(None, 0.5), (Some(0.5), 0.5), (Some(0.5), FOUND[1])] {
        let mut volumes = LocalVolumes::default();
        if let Some(level) = remembered {
            volumes.remembered.insert(DESK.to_owned(), level);
            volumes.left.insert(DESK.to_owned(), f64::from(FOUND[1]));
        }
        let mut backend = launched_with(volumes, &[DESK]);
        streams(&mut backend);
        backend.set_output_level(DESK, during);
        backend.poll();
        let left = left_after_a_move_in_the_fade(&mut backend, DESK, (100, 0.2), |b| b.stop());
        assert_eq!(left, FOUND[1], "{remembered:?} {during}");
    }
}

/// A headset plugged into the port `to`, which reads `reads`.
fn plugged_into(backend: &mut MockBackend, from: &str, to: &str, reads: f32) {
    backend.disconnect_output(from);
    backend.poll();
    backend.connect_output(to, "Desk");
    backend.set_output_level(to, reads);
    backend.list_outputs().unwrap();
    backend.move_output_settings(from, to).unwrap();
    backend.poll();
}

/// As in 0.9.4, where only the new ID is looked up (its local_volume.rs:92).
// covers: S384, S472
#[test]
fn an_output_turned_down_and_moved_to_another_port_plays_at_what_that_port_reads() {
    for reads in [0.0, 0.05, 0.6] {
        let mut backend = backend(&[DESK]);
        backend.set_output_level(DESK, 0.1);
        streams(&mut backend);
        backend.stop();
        backend.poll();
        plugged_into(&mut backend, DESK, "port-2", reads);
        streams(&mut backend);
        let plays = backend.driver_mut().endpoint_volume("port-2").unwrap();
        assert_eq!(plays.level, reads);
        let kept = backend.local_volumes().remembered["port-2"];
        assert_eq!(kept, f64::from(reads));
    }
}

/// As in 0.9.4: each new port plays at what it reads, the user's last move on
/// the port before included.
// covers: S384, S472
#[test]
fn ten_port_moves_in_a_row_each_play_at_what_the_port_reads() {
    for reads in [0.3, 0.7] {
        for streaming in [false, true] {
            let volumes = LocalVolumes {
                remembered: BTreeMap::from([(DESK.to_owned(), f64::from(0.4_f32))]),
                left: BTreeMap::from([(DESK.to_owned(), f64::from(FOUND[1]))]),
                ..LocalVolumes::default()
            };
            let mut backend = launched_with(volumes, &[DESK]);
            streams(&mut backend);
            let mut port = DESK.to_owned();
            let mut next = |backend: &mut MockBackend, number: usize| {
                if !streaming {
                    backend.stop();
                    backend.poll();
                }
                let to = format!("port-{number}");
                plugged_into(backend, &port, &to, reads);
                if !streaming {
                    streams(backend);
                }
                port = to;
                backend.driver_mut().endpoint_volume(&port).unwrap().level
            };
            for number in 0..10 {
                let plays = next(&mut backend, number);
                assert_eq!(plays, reads, "{number}, streaming: {streaming}");
            }
            backend.set_output_level("port-9", 0.2);
            backend.poll();
            assert_eq!(next(&mut backend, 10), reads, "streaming: {streaming}");
        }
    }
}

/// Comes back at 0.10, the level it was found at: 0.9.4 owes it until no
/// output fades (its device_volume.rs:354). It stayed at 0.70.
// covers: S472
#[test]
fn an_output_pulled_during_the_fade_gets_its_found_level_when_it_is_back() {
    let mut backend = backend(&[DESK]);
    backend.set_output_level(DESK, 0.1);
    streams(&mut backend);
    backend.driver().hold_fades(true);
    backend.stop();
    assert!(!backend.retiring.is_empty(), "still fading");
    backend.disconnect_output(DESK);
    backend.poll();
    backend.driver().hold_fades(false);
    while !backend.retiring.is_empty() {
        std::thread::sleep(Duration::from_millis(5));
        backend.poll();
    }
    backend.connect_output(DESK, "Desk");
    backend.set_output_level(DESK, 0.7);
    backend.list_outputs().unwrap();
    backend.poll();
    assert_eq!(levels(&mut backend)[1], 0.1);
}

/// Plays at 0.10, the level it last played at: in 0.9.4 a System slider move
/// while it is off (its device_volume.rs:418) changes nothing remembered
/// (its local_volume.rs:93). It played at 0.70.
// covers: S472
#[test]
fn a_slider_move_while_off_keeps_the_remembered_level_for_an_output_back_as_found() {
    let mut backend = backend(&[DESK]);
    backend.set_output_level(DESK, 0.7);
    streams(&mut backend);
    backend.set_output_level(DESK, 0.1);
    backend.poll();
    backend.stop();
    backend.poll();
    assert_eq!(levels(&mut backend)[1], 0.7);
    assert!(backend.set_device_volume(DESK, 0.1));
    backend.poll();
    backend.disconnect_output(DESK);
    backend.list_outputs().unwrap();
    backend.poll();
    backend.connect_output(DESK, "Desk");
    backend.set_output_level(DESK, 0.7);
    backend.list_outputs().unwrap();
    streams(&mut backend);
    assert_eq!(levels(&mut backend)[1], 0.1);
}

/// The per-app fake, noting the level writes made before each change.
struct AppLevelsSeen {
    fake: app_fakes::Shared<app_fakes::Fake>,
    record: crate::audio::mock::VolumeRecord,
    seen: WritesBefore,
}

impl AppEndpoints for AppLevelsSeen {
    fn app_default(&mut self, pid: u32, role: Role) -> Result<String, String> {
        self.fake.app_default(pid, role)
    }

    fn set_app_default(&mut self, pid: u32, role: Role, device: &str) -> Result<(), String> {
        self.seen.borrow_mut().push(self.record.writes());
        self.fake.set_app_default(pid, role, device)
    }
}

/// A crash left the default, or the app, on the cable, and the settings file
/// with the speakers' `found` level and the one they played at, `kept`, is
/// read only now, while they are at `reads`; `on` while a stream plays to them. With the writes made before
/// the sound came back.
fn a_late_read_after_a_crash(
    app: bool,
    (found, kept, reads): (f64, f64, f32),
    on: bool,
) -> (MockBackend, Option<Vec<VolumeWrite>>) {
    const PLAYER_PID: u32 = 2000;
    let mut backend = backend(&[]);
    backend.set_output_level(SPEAKERS, reads);
    let seen = WritesBefore::default();
    let calls = Calls::default();
    let mut fake = Fake::new(&calls);
    let mut store = Store::new(&calls);
    if !app {
        fake.console = Some(CABLE.to_owned());
        fake.multimedia = Some(CABLE.to_owned());
        store.record = Some(the_record());
        store.held = true;
    }
    let store = Shared(Arc::new(SyncRefCell::new(store)));
    let endpoints = super::tests::LevelsSeen {
        fake: Shared(Arc::new(SyncRefCell::new(fake))),
        record: backend.volume_record(),
        seen: Arc::clone(&seen),
    };
    backend.set_default_switch(Box::new(endpoints), Box::new(store.clone()));
    if app {
        backend.add_app(PLAYER_PID, "player.exe");
        let player = [app_fakes::process(PLAYER_PID, "player.exe")];
        let fake = Arc::new(SyncRefCell::new(app_fakes::Fake::new(&calls, &player)));
        let silent = render_interface(CABLE);
        for role in [Role::Console, Role::Multimedia] {
            fake.borrow_mut().put("player.exe", role, &silent);
        }
        let previous = Previous {
            recorded: 1,
            exe: "player.exe".into(),
            path: String::new(),
            console: String::new(),
            multimedia: String::new(),
            target: silent.clone(),
        };
        let store = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Store {
            calls,
            record: Some(AppRecord {
                silent,
                apps: vec![previous],
                ..AppRecord::default()
            }),
            failing: true,
        })));
        let endpoints = AppLevelsSeen {
            fake: app_fakes::Shared(fake),
            record: backend.volume_record(),
            seen: Arc::clone(&seen),
        };
        backend.set_app_output(Box::new(endpoints), Box::new(store.clone()));
        store.0.borrow_mut().failing = false;
    }
    store.0.borrow_mut().held = false;
    if on {
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        streams(&mut backend);
        assert_eq!(backend.playing_ids(), [SPEAKERS]);
    }
    assert!(on || seen.borrow().is_empty(), "nothing given back yet");
    backend.set_local_volumes(LocalVolumes {
        remembered: BTreeMap::from([(SPEAKERS.to_owned(), kept)]),
        found: BTreeMap::from([(SPEAKERS.to_owned(), found)]),
        ..LocalVolumes::default()
    });
    backend.restore_after_late_read();
    let before = seen.borrow().first().cloned();
    (backend, before)
}

// covers: S472, S525
#[test]
fn a_late_read_lowers_the_level_a_crash_left_before_the_original_sound_returns() {
    for app in [false, true] {
        let (mut backend, before) = a_late_read_after_a_crash(app, (0.2, 0.9, 0.9), false);
        let lowered = VolumeWrite::Level {
            id: SPEAKERS.to_owned(),
            level: 0.2,
        };
        assert_eq!(before, Some(vec![lowered]), "app: {app}");
        assert_eq!(levels(&mut backend)[0], 0.2);
        let kept = backend.local_volumes();
        assert_eq!(kept.found.get(SPEAKERS), None);
        assert_eq!(kept.remembered[SPEAKERS], 0.9);
    }
}

// covers: S472, S525
#[test]
fn a_late_read_leaves_a_level_the_user_set_after_the_crash() {
    for app in [false, true] {
        let (mut backend, before) = a_late_read_after_a_crash(app, (0.3, 0.5, 0.9), false);
        assert_eq!(before, Some(Vec::new()), "app: {app}");
        assert_eq!(levels(&mut backend)[0], 0.9);
        assert_eq!(backend.local_volumes().found[SPEAKERS], 0.3, "still owed");
    }
}

// covers: S472, S525
#[test]
fn a_late_read_never_raises_a_level_nor_touches_an_output_that_plays() {
    for app in [false, true] {
        let (mut backend, before) = a_late_read_after_a_crash(app, (0.9, 0.2, 0.2), false);
        assert_eq!(before, Some(Vec::new()), "app: {app}");
        assert_eq!(levels(&mut backend)[0], 0.2);
        assert_eq!(backend.local_volumes().found[SPEAKERS], 0.9, "still owed");
    }
    let (mut backend, _) = a_late_read_after_a_crash(false, (0.2, 0.9, 0.9), true);
    assert_eq!(levels(&mut backend)[0], 0.9);
    backend.stop();
    for _ in 0..10 {
        backend.poll();
    }
    assert_eq!(levels(&mut backend)[0], 0.2);
}

const PLAYER: SourceId = SourceId::App { root_pid: 2000 };

/// The speakers, found at `found`, play `source` and the user sets them to
/// `his`; no silent output is listed unless `silent`.
fn plays_at_his_level(
    source: &SourceId,
    (found, his): (f32, f32),
    silent: bool,
    linux: bool,
) -> (MockBackend, Shared<Fake>) {
    let mut backend = backend(&[SPEAKERS]);
    let fake = with_switch(&mut backend);
    if !silent {
        fake.0.borrow_mut().endpoints.retain(|one| one.id != CABLE);
    }
    if linux {
        backend.hold_out_default_sink();
    }
    backend.add_app(2000, "player.exe");
    backend.set_output_level(SPEAKERS, found);
    backend.follow_volumes();
    backend.start(source).unwrap();
    looks(&mut backend, &fake);
    assert!(
        copy_plays(&backend),
        "{source:?}, silent {silent}, linux {linux}"
    );
    backend.set_output_level(SPEAKERS, his);
    backend.follow_volumes();
    backend.poll();
    backend.driver().hold_fades(true);
    (backend, fake)
}

/// The driver lists the default the system has now, and the app looks at it.
fn looks(backend: &mut MockBackend, fake: &Shared<Fake>) {
    for _ in 0..3 {
        if let Some(default) = console(fake) {
            backend.set_default_output(&default);
        }
        backend.default_checked = None;
        backend.poll();
    }
}

fn copy_plays(backend: &MockBackend) -> bool {
    backend.playing_ids().iter().any(|id| id == SPEAKERS)
}

#[track_caller]
fn a_start_waits(backend: &MockBackend, turn: &str) {
    let waits = backend.session.is_none() && backend.next_start.is_some();
    assert!(waits, "no start waits: {turn}");
}

/// The last session's fade ends, and what waited for it goes ahead.
fn fade_ends(backend: &mut MockBackend, fake: &Shared<Fake>) {
    backend.driver().hold_fades(false);
    for _ in 0..200 {
        backend.poll();
        if backend.retiring.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(backend.retiring.is_empty(), "still fading");
    looks(backend, fake);
}

#[track_caller]
fn speakers_at(backend: &mut MockBackend, wanted: f32) {
    let now = levels(backend)[0];
    assert!((now - wanted).abs() < 1e-6, "{now}, not {wanted}");
}

// covers: S472, S491
#[test]
fn his_level_stays_when_the_whole_system_follows_an_app_and_none_is_silent() {
    for linux in [false, true] {
        for found in [0.9, 0.2] {
            for moved in [None, Some(0.3), Some(0.7)] {
                let (mut backend, fake) = plays_at_his_level(&PLAYER, (found, 0.5), false, linux);
                backend.start(&SourceId::WholeSystem).unwrap();
                a_start_waits(&backend, &format!("linux {linux}, {found}, {moved:?}"));
                if let Some(level) = moved {
                    backend.set_output_level(SPEAKERS, level);
                    backend.follow_volumes();
                }
                fade_ends(&mut backend, &fake);
                assert!(backend.session.is_some());
                speakers_at(&mut backend, moved.unwrap_or(0.5));
                backend.stop();
                fade_ends(&mut backend, &fake);
                speakers_at(&mut backend, found);
            }
        }
    }
}

/// He stops, turns the speakers another way and starts again at once, on
/// speakers only the computer's own sound plays on, or ones another app keeps.
// covers: S472
#[test]
fn a_level_set_between_a_stop_and_a_start_in_its_fade_stays_until_the_next_stop() {
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Ended {
        Stop,
        StopAndOff,
        LastSpeakerOff,
    }
    for ended in [Ended::Stop, Ended::StopAndOff, Ended::LastSpeakerOff] {
        for (kept_by_another, linux) in [(false, false), (true, false), (false, true), (true, true)]
        {
            for (found, his) in [(0.9, 0.2), (0.2, 0.8)] {
                let source = if kept_by_another {
                    SourceId::WholeSystem
                } else {
                    PLAYER
                };
                let (mut backend, fake) =
                    plays_at_his_level(&source, (found, 0.5), kept_by_another, linux);
                if ended == Ended::LastSpeakerOff {
                    // The network speaker's feed is what a new start waits for.
                    let cast = FakeCast::default();
                    cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
                    backend.set_cast(cast.link());
                    backend.poll();
                    backend.set_cast_enabled(KITCHEN, true).unwrap();
                    backend.driver().hold_fades(false);
                    backend.start(&source).unwrap();
                    fade_ends(&mut backend, &fake);
                    backend.driver().hold_fades(true);
                    speakers_at(&mut backend, 0.5);
                }
                if ended == Ended::LastSpeakerOff {
                    assert!(backend.driver().capture_feeds_cast());
                    backend.set_output_enabled(SPEAKERS, false).unwrap();
                    backend.set_cast_enabled(KITCHEN, false).unwrap();
                }
                backend.stop();
                if ended == Ended::StopAndOff {
                    backend.set_output_enabled(SPEAKERS, false).unwrap();
                }
                if kept_by_another {
                    backend.fail_output(SPEAKERS, Some(BackendError::DeviceBusy));
                }
                backend.set_output_level(SPEAKERS, his);
                backend.follow_volumes();
                backend.set_output_enabled(SPEAKERS, true).unwrap();
                // A slow machine must not let the feed's 30 ms run out first.
                for entry in &mut backend.retiring {
                    entry.since = Instant::now();
                }
                backend.start(&SourceId::WholeSystem).unwrap();
                let turn = format!("{ended:?}, kept {kept_by_another}, linux {linux}, {found}");
                a_start_waits(&backend, &turn);
                fade_ends(&mut backend, &fake);
                assert!(backend.session.is_some());
                assert!(!copy_plays(&backend), "{turn}");
                speakers_at(&mut backend, his);
                backend.stop();
                fade_ends(&mut backend, &fake);
                speakers_at(&mut backend, found);
            }
        }
    }
}

// covers: S472
#[test]
fn a_start_that_waits_and_never_plays_keeps_no_found_level_back() {
    enum Ends {
        Refused,
        Stopped,
        SwitchedOff,
        Busy,
    }
    for found in [0.9, 0.2] {
        for ends in [Ends::Refused, Ends::Stopped, Ends::SwitchedOff, Ends::Busy] {
            let (mut backend, fake) = plays_at_his_level(&PLAYER, (found, 0.5), true, false);
            backend.start(&SourceId::WholeSystem).unwrap();
            a_start_waits(&backend, &format!("{found}"));
            match ends {
                Ends::Refused => backend.refuse_captures(Some(BackendError::DeviceGone)),
                Ends::Stopped => backend.stop(),
                Ends::SwitchedOff => backend.set_output_enabled(SPEAKERS, false).unwrap(),
                Ends::Busy => backend.fail_output(SPEAKERS, Some(BackendError::DeviceBusy)),
            }
            fade_ends(&mut backend, &fake);
            assert!(backend.next_start.is_none());
            if matches!(ends, Ends::Busy) {
                speakers_at(&mut backend, 0.5);
                backend.set_output_enabled(SPEAKERS, false).unwrap();
                fade_ends(&mut backend, &fake);
            }
            speakers_at(&mut backend, found);
        }
    }
}

/// The app gives way to the whole system with no silent output listed: the
/// speakers stay on, at `his`, and only the computer's own sound is on them.
fn left_to_the_computer(found: f32, his: f32, linux: bool) -> (MockBackend, Shared<Fake>) {
    let (mut backend, fake) = plays_at_his_level(&PLAYER, (found, 0.5), false, linux);
    backend.start(&SourceId::WholeSystem).unwrap();
    a_start_waits(&backend, &format!("linux {linux}, {found}"));
    backend.set_output_level(SPEAKERS, his);
    backend.follow_volumes();
    fade_ends(&mut backend, &fake);
    assert!(!copy_plays(&backend), "the computer's own sound only");
    speakers_at(&mut backend, his);
    (backend, fake)
}

// covers: S472, S491
#[test]
fn a_speaker_left_to_the_computer_keeps_his_level_and_owes_the_found_one() {
    for linux in [false, true] {
        for found in [0.9, 0.2] {
            let (mut backend, _) = left_to_the_computer(found, 0.3, linux);
            for step in 0..12 {
                match step {
                    3 => backend.connect_output("lamp", "Lamp"),
                    6 => backend.disconnect_output("lamp"),
                    9 => {
                        backend.list_outputs().unwrap();
                    }
                    _ => backend.default_checked = None,
                }
                backend.poll();
                speakers_at(&mut backend, 0.3);
            }
            // Switched off, that is where it goes back.
            backend.set_output_enabled(SPEAKERS, false).unwrap();
            backend.poll();
            speakers_at(&mut backend, found);

            for quits in [false, true] {
                let (mut backend, _) = left_to_the_computer(found, 0.3, linux);
                if quits {
                    backend.driver().hold_fades(false);
                    backend.shut_down();
                    speakers_at(&mut backend, found);
                }
                let left = levels(&mut backend)[0];
                let mut relaunched = MockBackend::empty();
                relaunched.set_local_volumes(backend.local_volumes());
                relaunched.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
                relaunched.set_default_output(SPEAKERS);
                relaunched.set_output_level(SPEAKERS, left);
                relaunched.set_output_enabled(SPEAKERS, true).unwrap();
                relaunched.list_outputs().unwrap();
                relaunched.poll();
                let now = relaunched.driver_mut().endpoint_volume(SPEAKERS).unwrap();
                assert!(
                    (now.level - found).abs() < 1e-6,
                    "{} quits {quits}",
                    now.level
                );
            }
        }
    }
}

// covers: S472
#[test]
fn a_speaker_left_to_the_computer_leaves_nothing_to_the_next_session() {
    for linux in [false, true] {
        for found in [0.9, 0.2] {
            let (mut backend, fake) = left_to_the_computer(found, 0.3, linux);
            backend.stop();
            fade_ends(&mut backend, &fake);
            speakers_at(&mut backend, found);
            streams(&mut backend);
            backend.poll();
            speakers_at(&mut backend, found);
            backend.set_output_level(SPEAKERS, 0.4);
            backend.follow_volumes();
            backend.stop();
            fade_ends(&mut backend, &fake);
            speakers_at(&mut backend, 0.4);
            backend.start(&PLAYER).unwrap();
            backend.poll();
            speakers_at(&mut backend, 0.4);
        }
    }
}

/// Neither the found level nor another is written on the way, so a step of a
/// held key always starts from his.
// covers: S472, S491
#[test]
fn a_restart_by_the_app_writes_no_level_to_a_speaker_that_stays_on() {
    let (player, whole) = (PLAYER, SourceId::WholeSystem);
    let roads = [
        (&player, Some(&whole)),
        (&whole, Some(&player)),
        (&player, None),
        (&whole, None),
    ];
    for (from, to) in roads {
        for silent in [true, false] {
            // Only the computer's own sound is on it then, and nothing fades.
            if from == &whole && !silent {
                continue;
            }
            for linux in [false, true] {
                for found in [0.9, 0.2] {
                    for moved in [None, Some(0.3), Some(0.7)] {
                        let (mut backend, fake) =
                            plays_at_his_level(from, (found, 0.5), silent, linux);
                        if let Some(to) = to {
                            backend.start(to).unwrap();
                        } else {
                            let link = FakeAirPlay::new().link();
                            let mut started = Some(StartedSender::browsing(link, None));
                            backend.set_airplay_starter(Box::new(move || started.take()));
                            backend.sender_restart.failed(SenderStart::Due, 1);
                            backend.poll();
                        }
                        let turn = format!(
                            "{from:?} to {to:?}, silent {silent}, linux {linux}, {found}, {moved:?}"
                        );
                        a_start_waits(&backend, &turn);
                        if let Some(level) = moved {
                            backend.set_output_level(SPEAKERS, level);
                            backend.follow_volumes();
                        }
                        let before = backend.volume_record().writes();
                        fade_ends(&mut backend, &fake);
                        assert!(backend.session.is_some());
                        let left = to == Some(&whole) && !silent;
                        assert_eq!(copy_plays(&backend), !left, "{turn}");
                        assert_eq!(backend.volume_record().writes(), before, "{turn}");
                        speakers_at(&mut backend, moved.unwrap_or(0.5));
                    }
                }
            }
        }
    }
}
