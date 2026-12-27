//! The computer's own output until a speaker is on (S162), over the mock
//! driver, the default output's fakes and fake network speakers. Where the
//! master is the computer's volume, which no app has (S521), it plays on until
//! that speaker is heard.

use std::sync::Arc;
use std::time::Duration;

use audiosync_airplay::discovery::Device;
use audiosync_airplay::error::ErrorKind;
use audiosync_airplay::sender::SpeakerState;
use audiosync_cast::host::{AttemptId, HostEvent};
use audiosync_cast::session::SessionEvent;
use audiosync_core::policy::call_listeners::HOLD;
use audiosync_core::policy::system_volume::{first_network_row, master_for_gain, position_db};

use super::*;
use crate::audio::airplay::tests::{FakeAirPlay, OPEN_TXT, device, id_of, stereo_pair};
use crate::audio::app_output::render_interface;
use crate::audio::app_output::tests as app_fakes;
use crate::audio::backend::OutputKind;
use crate::audio::cast::tests::{FakeCast, KITCHEN, id as cast_id};
use crate::audio::default_output::tests::{CABLE, Calls, Fake, SPEAKERS, Shared, Store};
use crate::audio::mock::MockBackend;
use crate::audio::test_cells::SyncRefCell;
use crate::debug_log::{FILE_NAME, TEST_FLUSH, assert_in_order, read_messages, test_dir};

const DESK: &str = "desk";
const HEADSET: &str = "{0.0.0.00000000}.headset";
const PLAYER_PID: u32 = 2000;
const CALL_PID: u32 = 2100;
/// The computer's volume before a speaker is on, and the old master.
const FOUND: f32 = 0.7;
const OLD_MASTER: f64 = 80.0;
/// The fake sender's L.
const L: Duration = Duration::from_millis(1750);
const A_LONG_FADE: Duration = Duration::from_secs(3600);

struct World {
    backend: MockBackend,
    calls: Calls,
    default: Shared<Fake>,
    sender: FakeAirPlay,
    den: Device,
    cast: FakeCast,
}

/// The backend's own drop would wait for a long fade's end.
impl Drop for World {
    fn drop(&mut self) {
        self.backend.retiring.clear();
    }
}

impl World {
    /// The whole system streams with every speaker off.
    fn new() -> World {
        World::over(MockBackend::empty())
    }

    fn with(system_volume: bool) -> World {
        if system_volume {
            World::with_system_volume()
        } else {
            World::new()
        }
    }

    /// The same where the master is the computer's volume, right after the
    /// update to it, so the fold of the computer's speakers is still to come.
    fn with_system_volume() -> World {
        let mut backend = MockBackend::empty();
        backend.make_master_the_system_volume();
        World::over(backend)
    }

    fn over(mut backend: MockBackend) -> World {
        backend.set_stored_master(None);
        backend.set_master_volume(OLD_MASTER);
        backend.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
        backend.connect_output(DESK, "Desk");
        backend.connect_output_as(CABLE, "Cable", OutputKind::Virtual);
        backend.read_decibels(false);
        backend.set_default_output(SPEAKERS);
        backend.set_output_level(SPEAKERS, FOUND);
        for id in [SPEAKERS, DESK] {
            for on in [true, false] {
                backend.set_output_enabled(id, on).unwrap();
            }
        }
        backend.list_outputs().unwrap();
        let calls = Calls::default();
        let default = Shared(Arc::new(SyncRefCell::new(Fake::new(&calls))));
        let store = Shared(Arc::new(SyncRefCell::new(Store::new(&calls))));
        backend.set_default_switch(Box::new(default.clone()), Box::new(store));
        let sender = FakeAirPlay::new();
        backend.set_airplay(sender.link(), None);
        let den = device(1, "Den", OPEN_TXT);
        sender.appear(&den);
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        World {
            backend,
            calls,
            default,
            sender,
            den,
            cast,
        }
    }

    fn den_is(&mut self, state: SpeakerState) {
        self.sender.state(&self.den, state);
        self.backend.poll();
    }

    fn turn_den_on(&mut self) {
        let den = id_of(&self.den);
        self.backend.set_airplay_enabled(&den, true).unwrap();
    }

    /// The user switches the only speaker off, so the computer's own output is
    /// the default again.
    fn turn_den_off(&mut self) {
        let den = id_of(&self.den);
        self.backend.set_airplay_enabled(&den, false).unwrap();
        self.backend.poll();
    }

    /// The den is on and heard.
    fn den_returns(&mut self) {
        self.turn_den_on();
        self.den_is(SpeakerState::Connecting);
        self.den_is(SpeakerState::Playing);
        self.passes(L);
    }

    /// The stream stops and has faded out, so the next start isn't put off
    /// (S186).
    fn stops(&mut self) {
        self.backend.stop();
        self.backend.reap(true);
    }

    /// The stream starts again and waits for the old one's fade, which lasts
    /// until [`Self::has_faded`].
    #[track_caller]
    fn restarts(&mut self, source: &SourceId) {
        let _feeding = self.backend.cast.as_ref().unwrap().lease();
        self.backend.start(source).unwrap();
        self.backend.retiring.last_mut().unwrap().since += A_LONG_FADE;
        self.waits_for_the_fade();
    }

    /// The old stream's fade ends and the new one starts.
    fn has_faded(&mut self) {
        for entry in &mut self.backend.retiring {
            entry.since -= A_LONG_FADE;
        }
        std::thread::sleep(STOP_FADE_CAP);
        self.backend.poll();
        assert!(self.backend.session.is_some(), "it starts");
    }

    #[track_caller]
    fn waits_for_the_fade(&self) {
        assert!(self.backend.session.is_none(), "started already");
        assert!(self.backend.running_source().is_some());
    }

    /// The per-app outputs, which know `exe`; the stream is to start again.
    fn knows_app(&mut self, pid: u32, exe: &str) -> app_fakes::Shared<app_fakes::Fake> {
        self.stops();
        self.backend.add_app(pid, exe);
        let calls = Arc::clone(&self.calls);
        let known = [app_fakes::process(pid, exe)];
        let apps = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Fake::new(
            &calls, &known,
        ))));
        let store = app_fakes::Store {
            calls,
            record: None,
            failing: false,
        };
        self.backend
            .set_app_output(Box::new(apps.clone()), Box::new(store));
        apps
    }

    /// The whole system streams with every speaker off, and an app that can
    /// call plays on the computer's speakers.
    fn with_call_app(&mut self) -> app_fakes::Shared<app_fakes::Fake> {
        let apps = self.knows_app(CALL_PID, "call.exe");
        self.backend.start(&SourceId::WholeSystem).unwrap();
        self.backend.play_on(CALL_PID, SPEAKERS);
        apps
    }

    fn call_is(&mut self, on: bool) {
        self.backend.listen(CALL_PID, on);
        self.backend.poll();
    }

    /// No speaker gets the call, and the app's own output is set to `own`.
    #[track_caller]
    fn call_is_left_out(&self, apps: &app_fakes::Shared<app_fakes::Fake>, own: &str) {
        assert_eq!(self.backend.driver().capture_left_out(), [CALL_PID]);
        assert_eq!(apps.0.borrow().output("call.exe", Role::Console), own);
    }

    fn kitchen_plays(&mut self) {
        self.cast.report(HostEvent::Session {
            attempt: AttemptId(1),
            device: cast_id(KITCHEN),
            event: SessionEvent::Playing,
        });
        self.backend.poll();
    }

    /// The user moves the volume of output `id` in the system.
    fn turns(&mut self, id: &str, level: f32) {
        self.backend.set_output_level(id, level);
        self.backend.follow_volumes();
    }

    fn passes(&mut self, span: Duration) {
        self.backend.hold_ui_loop(span);
        self.backend.poll();
    }

    fn console(&self) -> Option<String> {
        self.default.0.borrow().console.clone()
    }

    fn level(&mut self) -> f32 {
        let volume = self.backend.driver_mut().endpoint_volume(SPEAKERS);
        volume.unwrap().level
    }

    fn gains(&self) -> Vec<f32> {
        let gain = |id: &String| self.backend.playing_params(id).unwrap().gain;
        self.backend.playing_ids().iter().map(gain).collect()
    }

    /// The computer plays by itself at `level`, and no copy sounds.
    #[track_caller]
    fn plays_alone_at(&mut self, level: f32) {
        assert_eq!(self.console().as_deref(), Some(SPEAKERS));
        let now = self.level();
        assert!((now - level).abs() < 1e-3, "{now}");
        assert!(self.gains().iter().all(|gain| *gain == 0.0));
    }

    /// A speaker is on and not heard yet, with the computer at `level`.
    #[track_caller]
    fn waits_for_a_speaker_at(&mut self, level: f32) {
        if self.backend.master_is_system_volume() {
            self.plays_alone_at(level);
        } else {
            self.has_given_way_at(OLD_MASTER, level);
            assert!(!self.backend.own_output_plays(), "the keys are AudioSync's");
        }
    }

    #[track_caller]
    fn has_given_way(&mut self) {
        self.has_given_way_at(OLD_MASTER, FOUND);
    }

    /// The default has moved and every copy sounds, with the others at
    /// `master`; the computer's volume is folded only where it is the master,
    /// and stays at `own` elsewhere.
    #[track_caller]
    fn has_given_way_at(&mut self, master: f64, own: f32) {
        assert_eq!(self.console().as_deref(), Some(CABLE));
        let now = self.level();
        let folds = self.backend.master_is_system_volume();
        assert!(if folds { now < 0.5 } else { now == own }, "{now}");
        assert!(self.gains().iter().all(|gain| *gain > 0.0));
        near(self.backend.policy.master(), master);
    }
}

/// The others' master once the computer was turned down from [`FOUND`] to
/// `level`.
fn lowered_to(level: f32) -> f64 {
    let db = |level: f32| position_db(f64::from(level) * 100.0);
    master_for_gain(position_db(OLD_MASTER) + db(level) - db(FOUND))
}

/// The same, unless the master is AudioSync's own, which stays (S521).
fn others_at(level: f32, system_volume: bool) -> f64 {
    if system_volume {
        lowered_to(level)
    } else {
        OLD_MASTER
    }
}

#[track_caller]
fn near(a: f64, b: f64) {
    assert!((a - b).abs() < 0.02, "{a} and {b}");
}

// covers: S162, S469, S502
#[test]
fn the_computer_gives_way_as_the_first_airplay_speaker_is_switched_on() {
    for system_volume in [false, true] {
        let mut world = World::with(system_volume);
        world.turn_den_on();
        world.waits_for_a_speaker_at(FOUND);
        // Its row and its gain are the ones it has after the fold too.
        let row = world.backend.airplay_speakers()[0].volume;
        if system_volume {
            near(row, first_network_row(position_db(OLD_MASTER)));
        }
        near(world.backend.policy.master(), OLD_MASTER);
        for state in [SpeakerState::Connecting, SpeakerState::Playing] {
            world.den_is(state);
            world.waits_for_a_speaker_at(FOUND);
        }
        let last = Duration::from_millis(1);
        world.passes(L - last);
        world.waits_for_a_speaker_at(FOUND);
        world.passes(last);
        world.has_given_way();
    }
}

// covers: S162, S469, S502
#[test]
fn the_computer_gives_way_as_the_first_cast_speaker_is_switched_on() {
    for system_volume in [false, true] {
        let mut world = World::with(system_volume);
        world.backend.set_cast_enabled(KITCHEN, true).unwrap();
        world.waits_for_a_speaker_at(FOUND);
        world.backend.poll();
        world.waits_for_a_speaker_at(FOUND);
        world.kitchen_plays();
        world.has_given_way();
    }
}

// covers: S162, S469, S496
#[test]
fn the_volume_keys_move_the_computers_speakers_from_the_first_sound_of_a_network_speaker() {
    for untagged in [false, true] {
        for cast in [false, true] {
            let mut world = World::with_system_volume();
            world.backend.read_decibels(untagged);
            if cast {
                world.backend.set_cast_enabled(KITCHEN, true).unwrap();
                world.backend.poll();
                world.kitchen_plays();
            } else {
                world.turn_den_on();
                world.den_is(SpeakerState::Playing);
                world.passes(L);
            }
            world.has_given_way();
            for moved in [0.25, 0.35] {
                world.turns(CABLE, moved);
                near(world.level().into(), moved.into());
            }
        }
    }
}

// covers: S162, S469, S502
#[test]
fn the_computer_gives_way_as_the_first_local_speaker_is_switched_on() {
    for system_volume in [false, true] {
        for id in [DESK, SPEAKERS] {
            let mut world = World::with(system_volume);
            world.backend.set_output_enabled(id, true).unwrap();
            if !system_volume {
                world.waits_for_a_speaker_at(FOUND);
            }
            world.backend.poll();
            assert_eq!(world.backend.playing_ids(), [id]);
            let started = world.backend.driver().start_gains().last().cloned();
            let (output, gain) = started.unwrap();
            assert_eq!((output.as_str(), gain == 0.0), (id, system_volume));
            world.has_given_way();
        }
    }
}

// covers: S162, S331
#[test]
fn a_first_speaker_that_refuses_is_silence_until_it_plays() {
    let mut world = World::new();
    world
        .backend
        .fail_output(DESK, Some(BackendError::DeviceBusy));
    world.backend.set_output_enabled(DESK, true).unwrap();
    for _ in 0..2 * BUSY_RETRY_POLLS {
        world.waits_for_a_speaker_at(FOUND);
        world.backend.poll();
    }
    world.turn_den_on();
    world.den_is(SpeakerState::Connecting);
    world.sender.fail(&world.den, ErrorKind::PasswordRequired);
    for _ in 0..2 {
        world.backend.poll();
        world.waits_for_a_speaker_at(FOUND);
    }
    assert!(world.backend.playing_ids().is_empty());

    world.backend.fail_output(DESK, None);
    for _ in 0..=BUSY_RETRY_POLLS {
        world.backend.poll();
    }
    world.has_given_way();
}

// covers: S469, S470, S502
#[test]
fn a_default_the_system_wont_move_leaves_nothing_folded() {
    for system_volume in [false, true] {
        for (role, linux) in [
            (Role::Console, false),
            (Role::Multimedia, false),
            (Role::Console, true),
        ] {
            for on_at_start in [false, true] {
                let mut world = World::with(system_volume);
                if linux {
                    world.backend.hold_out_default_sink();
                }
                world.default.0.borrow_mut().refuse = Some(role);
                if on_at_start {
                    world.stops();
                }
                world.backend.set_output_enabled(DESK, true).unwrap();
                if on_at_start {
                    world.backend.start(&SourceId::WholeSystem).unwrap();
                }
                world.backend.poll();
                assert_eq!(world.console().as_deref(), Some(SPEAKERS));
                near(world.level().into(), FOUND.into());
                assert_eq!(world.backend.playing_ids(), [DESK]);
                assert!(world.gains()[0] > 0.0);
                near(world.backend.policy.settings(SPEAKERS).volume, 60.0);
                let stored = world.backend.stored_master();
                assert_eq!(stored.is_some(), system_volume);
                assert!(stored.is_none_or(|stored| !stored.folded.contains(SPEAKERS)));
                // Nor do its rows in the presets give anything up (S516).
                let folds = world.backend.take_row_folds();
                assert!(folds.iter().all(|fold| fold.row(60.0) == 60.0));
            }
        }
    }
}

// covers: S162, S469, S522
#[test]
fn a_network_speaker_that_drops_out_leaves_silence_and_an_unplugged_one_the_computer() {
    let mut world = World::new();
    world.turn_den_on();
    world.den_is(SpeakerState::Playing);
    world.passes(L);
    world.has_given_way();
    for state in [
        SpeakerState::Unannounced,
        SpeakerState::Connecting,
        SpeakerState::Playing,
    ] {
        world.den_is(state);
        world.has_given_way();
    }
    world.passes(L);
    world.has_given_way();

    let mut world = World::new();
    world.backend.set_output_enabled(DESK, true).unwrap();
    world.has_given_way();
    world.backend.disconnect_output(DESK);
    world.backend.poll();
    assert!(world.backend.playing_ids().is_empty());
    world.plays_alone_at(FOUND);
    assert!(world.backend.own_output_plays());
    world.backend.connect_output(DESK, "Desk");
    world.backend.poll();
    assert_eq!(world.backend.playing_ids(), [DESK]);
    world.has_given_way();
}

// covers: S162
#[test]
fn the_computer_gives_way_to_the_speaker_heard_first_not_the_one_switched_on_first() {
    let mut world = World::with_system_volume();
    world.turn_den_on();
    world.den_is(SpeakerState::Connecting);
    world.backend.set_cast_enabled(KITCHEN, true).unwrap();
    world.backend.poll();
    world.plays_alone_at(FOUND);
    world.kitchen_plays();
    world.has_given_way();
    let folded = world.level();
    world.den_is(SpeakerState::Playing);
    world.passes(L);
    world.has_given_way();
    near(world.level().into(), folded.into());
}

// covers: S162, S502
#[test]
fn a_stop_while_the_first_speaker_connects_leaves_the_computer_as_it_was() {
    let mut world = World::with_system_volume();
    world.calls.borrow_mut().clear();
    world.turn_den_on();
    world.den_is(SpeakerState::Playing);
    world.backend.stop();
    world.passes(L);
    world.plays_alone_at(FOUND);
    assert!(world.calls.borrow().is_empty());
    assert!(
        world.backend.stored_master().is_none(),
        "the fold is still to come"
    );

    // On before the start, it takes the computer's output over at once.
    world.backend.start(&SourceId::WholeSystem).unwrap();
    world.has_given_way();
}

// covers: S502, S506
#[test]
fn a_volume_moved_while_the_fold_waits_is_the_one_it_starts_from() {
    for (moves, others) in [
        ([0.7, 0.5], lowered_to(0.5)),
        ([0.5, 0.2], lowered_to(0.2)),
        ([0.2, 0.7], OLD_MASTER),
        ([0.9, 0.9], OLD_MASTER),
        ([0.9, 0.5], lowered_to(0.5)),
    ] {
        let mut world = World::with_system_volume();
        world.turn_den_on();
        world.den_is(SpeakerState::Playing);
        for level in moves {
            world.turns(SPEAKERS, level);
            world.plays_alone_at(level);
        }
        for (muted, others) in [(false, others), (true, 0.0), (false, others)] {
            world.backend.mute_output(SPEAKERS, muted);
            world.backend.follow_volumes();
            near(world.backend.policy.master(), others);
        }
        world.passes(L);
        assert_eq!(world.console().as_deref(), Some(CABLE));
        near(world.backend.policy.master(), others);
        // The computer's own fold counts from where it stands now.
        let before =
            position_db(f64::from(moves[1]) * 100.0) + position_db(OLD_MASTER) + position_db(60.0);
        let now = position_db(f64::from(world.level()) * 100.0);
        assert!(
            now <= before + 0.01 && now > before - 0.76,
            "{now} {before}"
        );
    }
}

// covers: S502, S506
#[test]
fn a_new_default_while_the_fold_waits_brings_no_speaker_back_up() {
    let mut world = World::with_system_volume();
    world.backend.connect_output(HEADSET, "Headset");
    world.backend.set_output_level(HEADSET, 0.9);
    world.turn_den_on();
    world.den_is(SpeakerState::Playing);
    world.turns(SPEAKERS, 0.5);
    world.backend.set_default_output(HEADSET);
    world.default.0.borrow_mut().console = Some(HEADSET.to_owned());
    for _ in 0..2 {
        world.backend.system_master.check_soon();
        world.backend.poll();
    }
    near(world.backend.policy.master(), lowered_to(0.5));
    world.passes(L);
    assert_eq!(world.console().as_deref(), Some(CABLE));
    near(world.backend.policy.master(), lowered_to(0.5));
}

/// A headset's call has a level of its own, no move of the user's.
// covers: S502, S505, S512
#[test]
fn a_call_while_the_fold_waits_moves_no_other_speaker() {
    for call in [1.0, 0.1] {
        for ends_first in [true, false] {
            let mut world = World::with_system_volume();
            world.turn_den_on();
            world.den_is(SpeakerState::Playing);
            world.turns(SPEAKERS, 0.5);
            for in_call in [true, false] {
                if in_call {
                    world.backend.enter_call_mode(SPEAKERS, call);
                } else if ends_first {
                    world.backend.leave_call_mode(SPEAKERS, 0.5);
                }
                world.backend.follow_volumes();
                for _ in 0..2 {
                    near(world.backend.policy.master(), lowered_to(0.5));
                    world.backend.system_master.check_soon();
                    world.backend.poll();
                }
                near(world.backend.policy.master(), lowered_to(0.5));
            }
            world.passes(L);
            assert_eq!(world.console().as_deref(), Some(CABLE));
            near(world.backend.policy.master(), lowered_to(0.5));
        }
    }
}

// covers: S502
#[test]
fn a_volume_raised_from_0_and_lowered_while_the_fold_waits_lowers_the_others() {
    let mut world = World::with_system_volume();
    world.turns(SPEAKERS, 0.0);
    world.turn_den_on();
    world.den_is(SpeakerState::Playing);
    near(world.backend.policy.master(), 0.0);
    world.turns(SPEAKERS, FOUND);
    near(world.backend.policy.master(), OLD_MASTER);
    world.turns(SPEAKERS, 0.5);
    near(world.backend.policy.master(), lowered_to(0.5));
}

// covers: S162, S502
#[test]
fn the_computer_gives_way_as_the_first_stereo_pair_is_switched_on() {
    for system_volume in [false, true] {
        let mut world = World::with(system_volume);
        world.sender.set_airplay2(true);
        let (pair, left, right) = stereo_pair();
        world.sender.appear_in(&left, &pair);
        world.sender.appear_in(&right, &pair);
        world.sender.target(&pair);
        world.backend.poll();
        let id = pair.id.to_string();
        world.backend.set_airplay_enabled(&id, true).unwrap();
        for state in [SpeakerState::Connecting, SpeakerState::Playing] {
            world.sender.state(&left, state);
            world.sender.state(&right, state);
            world.backend.poll();
            world.waits_for_a_speaker_at(FOUND);
        }
        world.turns(SPEAKERS, 0.5);
        world.waits_for_a_speaker_at(0.5);
        world.passes(L);
        world.has_given_way_at(others_at(0.5, system_volume), 0.5);
    }
}

// covers: S162, S252, S502
#[test]
fn a_preset_recalled_while_the_first_speaker_connects_brings_its_own_levels() {
    let mut world = World::with_system_volume();
    world.turn_den_on();
    world.den_is(SpeakerState::Connecting);
    let den = id_of(&world.den);
    // What a recall asks for: the levels first, then its speakers.
    world.backend.set_output_volume(SPEAKERS, 30.0);
    world.backend.set_airplay_volume(&den, 45.0);
    world.plays_alone_at(FOUND);
    world.backend.set_output_enabled(SPEAKERS, true).unwrap();
    world.backend.poll();
    world.has_given_way();
    near(world.backend.airplay_speakers()[0].volume, 45.0);
    // On the cube law the positions multiply; Linux rounds down to a percent.
    let folded = f64::from(FOUND) * OLD_MASTER * 0.3;
    let now = f64::from(world.level()) * 100.0;
    assert!(now < folded + 0.01 && now > folded - 1.01, "{now} {folded}");
}

// covers: S162, S412, S502
#[test]
fn a_sleep_while_the_first_speaker_connects_leaves_the_computer_as_it_was() {
    for system_volume in [false, true] {
        let mut world = World::with(system_volume);
        world.turn_den_on();
        world.den_is(SpeakerState::Playing);
        world.turns(SPEAKERS, 0.5);
        world.backend.notify_power(PowerNotice::Suspend);
        world.backend.poll();
        world.waits_for_a_speaker_at(0.5);
        world.backend.pass_wall_time(Duration::from_secs(2 * 3600));
        world.backend.notify_power(PowerNotice::Resume);
        for state in [SpeakerState::Connecting, SpeakerState::Playing] {
            world.den_is(state);
            world.waits_for_a_speaker_at(0.5);
        }
        world.passes(L);
        world.has_given_way_at(others_at(0.5, system_volume), 0.5);
    }
}

// covers: S162, S471, S502
#[test]
fn a_captured_apps_own_output_moves_as_the_first_speaker_is_switched_on() {
    for system_volume in [false, true] {
        let mut world = World::with(system_volume);
        let apps = world.knows_app(PLAYER_PID, "player.exe");
        let app = SourceId::App {
            root_pid: PLAYER_PID,
        };
        world.backend.start(&app).unwrap();
        world.backend.play_on(PLAYER_PID, SPEAKERS);
        let own_output = || apps.0.borrow().output("player.exe", Role::Console);
        world.turn_den_on();
        assert_eq!(own_output().is_empty(), system_volume);
        world.den_is(SpeakerState::Playing);
        assert_eq!(own_output().is_empty(), system_volume);
        world.plays_alone_at(FOUND);
        world.passes(L);
        assert_eq!(own_output(), render_interface(CABLE));
        assert_eq!(world.level() < 0.5, system_volume);
    }
}

// covers: S162, S186
#[test]
fn a_speaker_switched_on_while_a_restart_waits_for_the_fade_silences_the_computer_at_once() {
    for speaker in [DESK, SPEAKERS, KITCHEN, "den"] {
        let mut world = World::new();
        world.restarts(&SourceId::WholeSystem);
        world.plays_alone_at(FOUND);
        match speaker {
            "den" => world.turn_den_on(),
            KITCHEN => world.backend.set_cast_enabled(KITCHEN, true).unwrap(),
            id => world.backend.set_output_enabled(id, true).unwrap(),
        }
        world.waits_for_the_fade();
        world.waits_for_a_speaker_at(FOUND);
    }
}

// covers: S162, S186, S522
#[test]
fn a_speaker_plugged_in_while_a_restart_waits_for_the_fade_silences_the_computer_at_once() {
    for told in [false, true] {
        let mut world = World::new();
        world.backend.set_output_enabled(DESK, true).unwrap();
        world.backend.disconnect_output(DESK);
        world.backend.poll();
        world.backend.reap(true);
        world.restarts(&SourceId::WholeSystem);
        world.plays_alone_at(FOUND);
        world.backend.connect_output(DESK, "Desk");
        if told {
            world.backend.follow_outputs();
        } else {
            world.backend.poll();
        }
        world.waits_for_the_fade();
        world.waits_for_a_speaker_at(FOUND);
    }
}

// covers: S162, S186, S471
#[test]
fn a_captured_app_moves_as_its_restart_begins_after_the_fade() {
    let mut world = World::new();
    let apps = world.knows_app(PLAYER_PID, "player.exe");
    let app = SourceId::App {
        root_pid: PLAYER_PID,
    };
    world.backend.start(&app).unwrap();
    world.backend.play_on(PLAYER_PID, SPEAKERS);
    world.restarts(&app);
    world.backend.set_output_enabled(DESK, true).unwrap();
    assert!(!world.backend.own_output_plays());
    world.has_faded();
    let own_output = apps.0.borrow().output("player.exe", Role::Console);
    assert_eq!(own_output, render_interface(CABLE));
}

// covers: S162, S186
#[test]
fn a_restart_that_waits_for_the_fade_gives_the_default_back_only_after_it_and_a_stop_ends_it() {
    let mut world = World::new();
    world.backend.set_output_enabled(DESK, true).unwrap();
    world.backend.poll();
    world.backend.driver().hold_fades(true);
    world.restarts(&SourceId::WholeSystem);
    world.backend.set_output_enabled(DESK, false).unwrap();
    world.backend.poll();
    world.waits_for_the_fade();
    assert_eq!(world.console().as_deref(), Some(CABLE), "still fading");
    world.backend.driver().hold_fades(false);
    world.has_faded();
    world.plays_alone_at(FOUND);

    world.restarts(&SourceId::WholeSystem);
    world.backend.stop();
    world.calls.borrow_mut().clear();
    world.backend.set_output_enabled(DESK, true).unwrap();
    world.turn_den_on();
    world.backend.follow_outputs();
    world.backend.poll();
    world.plays_alone_at(FOUND);
    assert!(world.calls.borrow().is_empty());
}

/// As 0.9.4 did: one captured app is silent on the computer as long as a
/// network speaker is on, and heard there again once the only local one is
/// unplugged; the apps of a mix are always heard there.
// covers: S471, S522
#[test]
fn a_captured_app_is_heard_on_the_computer_again_only_when_the_last_speaker_is_unplugged() {
    let app = SourceId::App {
        root_pid: PLAYER_PID,
    };
    let mix = SourceId::Apps {
        root_pids: vec![PLAYER_PID],
        executables: vec!["player.exe".to_owned()],
    };
    for (source, moves) in [(app, true), (mix, false)] {
        for away in [false, true] {
            for before_the_start in [false, true] {
                let mut world = World::new();
                let apps = world.knows_app(PLAYER_PID, "player.exe");
                if away {
                    world.turn_den_on();
                } else {
                    world.backend.set_output_enabled(DESK, true).unwrap();
                }
                let own_output = || apps.0.borrow().output("player.exe", Role::Console);
                let silent = render_interface(CABLE);
                if !before_the_start {
                    world.backend.start(&source).unwrap();
                    world.backend.play_on(PLAYER_PID, SPEAKERS);
                    world.backend.app_checked = None;
                    world.backend.poll();
                    assert_eq!(own_output() == silent, moves);
                }
                if away {
                    world.sender.gone(&world.den);
                } else {
                    world.backend.disconnect_output(DESK);
                }
                world.backend.poll();
                if before_the_start {
                    world.backend.start(&source).unwrap();
                    world.backend.play_on(PLAYER_PID, SPEAKERS);
                }
                world.backend.app_checked = None;
                world.backend.poll();
                assert_eq!(own_output() == silent, moves && away);
                assert_eq!(world.console().as_deref(), Some(SPEAKERS));
            }
        }
    }
}

// covers: S162, S485, S486, S487
#[test]
fn a_call_is_left_out_before_the_first_speaker_is_heard_and_stays_where_it_plays() {
    for runs_at_the_click in [true, false] {
        let mut world = World::with_system_volume();
        let apps = world.with_call_app();
        if runs_at_the_click {
            world.call_is(true);
            world.call_is_left_out(&apps, "");
        }
        world.turn_den_on();
        world.den_is(SpeakerState::Connecting);
        if !runs_at_the_click {
            world.call_is(true);
        }
        world.den_is(SpeakerState::Playing);
        world.plays_alone_at(FOUND);
        world.call_is_left_out(&apps, "");
        // In the step that moves the default, not at the next look at calls.
        world.passes(L);
        world.has_given_way();
        world.call_is_left_out(&apps, &render_interface(SPEAKERS));
    }
}

/// Sent there after the move, it had followed the default onto the cable, and
/// the other speakers played it for a moment.
// covers: S162, S486
#[test]
fn a_call_is_sent_to_its_output_before_the_default_moves_for_the_first_speaker() {
    let mut world = World::new();
    let apps = world.with_call_app();
    world.call_is(true);
    world.calls.borrow_mut().clear();
    world.turn_den_on();
    world.has_given_way();
    world.call_is_left_out(&apps, &render_interface(SPEAKERS));
    assert_in_order(
        &world.calls.borrow(),
        &[
            "set call.exe console",
            "set call.exe multimedia",
            "set Console",
            "set Multimedia",
        ],
    );
}

/// Nothing left it out yet: the default moves before the capture opens.
// covers: S469, S485, S486
#[test]
fn a_call_that_runs_as_the_stream_starts_is_sent_to_its_output_before_the_default_moves() {
    let mut world = World::new();
    let apps = world.knows_app(CALL_PID, "call.exe");
    world.backend.set_output_enabled(DESK, true).unwrap();
    world.backend.play_on(CALL_PID, SPEAKERS);
    world.backend.listen(CALL_PID, true);
    world.calls.borrow_mut().clear();
    world.backend.start(&SourceId::WholeSystem).unwrap();
    assert_eq!(world.console().as_deref(), Some(CABLE));
    world.call_is_left_out(&apps, &render_interface(SPEAKERS));
    let order = ["set call.exe console", "set Console"];
    assert_in_order(&world.calls.borrow(), &order);
}

// covers: S162, S487
#[test]
fn on_linux_a_call_is_pointed_at_its_output_before_the_default_moves() {
    let mut world = World::new();
    world.backend.point_streams();
    world.backend.add_app(CALL_PID, "call");
    world.backend.play_on(CALL_PID, SPEAKERS);
    world.call_is(true);
    world.calls.borrow_mut().clear();
    world.backend.log_captures_to(&world.calls);
    world.turn_den_on();
    world.has_given_way();
    assert_in_order(&world.calls.borrow(), &["point 2100 Some", "set Console"]);
}

/// The music's own streams carry it from the click on, wherever the call
/// plays, and the copy starts only once they are what is heard.
// covers: S162, S480, S485
#[cfg(windows)]
#[test]
fn a_call_is_never_captured_as_the_computers_own_speakers_are_switched_on() {
    for call_on in [SPEAKERS, DESK] {
        let mut world = World::new();
        let _apps = world.with_call_app();
        let backend = &mut world.backend;
        backend.add_app(PLAYER_PID, "player.exe");
        backend.play_on(PLAYER_PID, SPEAKERS);
        backend.move_session(CALL_PID, SPEAKERS, call_on);
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        let before = backend.driver().capture_routes().len();
        backend.driver().hold_capture_move(true);
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        backend.poll();
        assert!(backend.playing_ids().is_empty(), "{call_on}");
        backend.driver().hold_capture_move(false);
        backend.poll();
        assert_eq!(backend.playing_ids(), [SPEAKERS]);
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        world.has_given_way();
        let backend = &mut world.backend;
        backend.set_default_output(CABLE);
        backend.move_session(PLAYER_PID, SPEAKERS, CABLE);
        backend.poll();
        let routes = backend.driver().capture_routes();
        assert!(!routes[before..].contains(&None), "{call_on}: {routes:?}");
        assert_eq!(routes.last(), Some(&Some(CABLE.to_owned())));
        assert_eq!(backend.driver().capture_players(), None);
    }
}

// covers: S162, S485, S486
#[test]
fn a_call_that_begins_as_the_first_speaker_is_heard_is_left_out_before_the_default_moves() {
    let mut world = World::new();
    let apps = world.with_call_app();
    let dir = test_dir("controller-call-before-the-first-speaker");
    let log = DebugLog::new(Some(dir.join(FILE_NAME)));
    world.backend.set_debug_log(log.clone());
    world.backend.listen(CALL_PID, true);
    world.backend.set_output_enabled(DESK, true).unwrap();
    world.has_given_way();
    world.call_is_left_out(&apps, &render_interface(SPEAKERS));
    assert!(log.flush(TEST_FLUSH), "the log is written");
    assert_in_order(
        &read_messages(&dir.join(FILE_NAME)),
        &[
            "call: call.exe listens to a microphone, left out",
            "default output: moved to the silent endpoint",
        ],
    );
}

/// The per-app interface failed its check at launch.
// covers: S162, S486
#[test]
fn a_call_before_the_first_speaker_is_heard_has_the_per_app_interface_checked_again() {
    let mut world = World::with_system_volume();
    world.backend.add_app(CALL_PID, "call.exe");
    let calls = app_fakes::Calls::default();
    let known = [app_fakes::process(CALL_PID, "call.exe")];
    let apps = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Fake::new(
        &calls, &known,
    ))));
    let store = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Store {
        calls,
        record: None,
        failing: false,
    })));
    let seam = apps.clone();
    let probe =
        move || -> Option<AppOutput> { Some((Box::new(seam.clone()), Box::new(store.clone()))) };
    world.backend.set_app_output_retry(Box::new(probe));
    world.backend.play_on(CALL_PID, SPEAKERS);
    world.turn_den_on();
    world.call_is(true);
    world.call_is_left_out(&apps, "");
    assert!(world.backend.app_output.is_some(), "before the move");
    world.den_is(SpeakerState::Playing);
    world.passes(L);
    world.call_is_left_out(&apps, &render_interface(SPEAKERS));
}

// covers: S162, S485, S486
#[test]
fn a_call_that_ends_before_the_first_speaker_is_heard_joins_the_stream_unmoved() {
    let mut world = World::with_system_volume();
    let apps = world.with_call_app();
    world.call_is(true);
    world.turn_den_on();
    world.den_is(SpeakerState::Playing);
    world.call_is(false);
    world.call_is_left_out(&apps, "");
    world.backend.calls_clock -= Duration::from_secs_f64(HOLD);
    world.backend.poll();
    assert!(world.backend.driver().capture_left_out().is_empty());
    world.passes(L);
    world.has_given_way();
    assert_eq!(apps.0.borrow().output("call.exe", Role::Console), "");
}

// covers: S162, S485, S486
#[test]
fn a_call_stays_left_out_while_the_only_speaker_drops_out_and_returns() {
    let mut world = World::new();
    let apps = world.with_call_app();
    world.turn_den_on();
    world.den_is(SpeakerState::Playing);
    world.passes(L);
    world.call_is(true);
    let own = render_interface(SPEAKERS);
    world.call_is_left_out(&apps, &own);
    for state in [
        SpeakerState::Unannounced,
        SpeakerState::Connecting,
        SpeakerState::Playing,
    ] {
        world.den_is(state);
        world.has_given_way();
        world.call_is_left_out(&apps, &own);
    }
    world.passes(L);
    world.has_given_way();
    world.call_is_left_out(&apps, &own);
}

/// A call pinned to the computer's speakers while the default is the silent
/// endpoint.
fn in_a_pinned_call() -> (World, app_fakes::Shared<app_fakes::Fake>) {
    let mut world = World::new();
    let apps = world.with_call_app();
    world.backend.connect_output(HEADSET, "Headset");
    world.backend.add_app(PLAYER_PID, "player.exe");
    world.backend.play_on(PLAYER_PID, SPEAKERS);
    world.turn_den_on();
    world.den_is(SpeakerState::Playing);
    world.passes(L);
    world.call_is(true);
    assert_eq!(world.console().as_deref(), Some(CABLE));
    world.call_is_left_out(&apps, &render_interface(SPEAKERS));
    (world, apps)
}

/// [`in_a_pinned_call`] once the only speaker was switched off, so the
/// computer's speakers are the default again.
fn in_a_pinned_call_with_the_default_back() -> (World, app_fakes::Shared<app_fakes::Fake>) {
    let (mut world, apps) = in_a_pinned_call();
    world.turn_den_off();
    assert_eq!(world.console().as_deref(), Some(SPEAKERS));
    world.call_is_left_out(&apps, &render_interface(SPEAKERS));
    (world, apps)
}

impl World {
    /// The user picks the headset, and the music's stream follows.
    fn picks_the_headset(&mut self) {
        self.backend.move_session(PLAYER_PID, SPEAKERS, HEADSET);
        self.picks(HEADSET);
    }

    /// The user picks output `id`.
    fn picks(&mut self, id: &str) {
        let picked = Some(id.to_owned());
        self.default.0.borrow_mut().console.clone_from(&picked);
        self.default.0.borrow_mut().multimedia = picked;
        self.backend.set_default_output(id);
        self.backend.follow_outputs();
    }

    /// The next regular look at the calls, 0.5 s later.
    fn looks_again(&mut self) {
        self.backend.calls_clock -= Duration::from_millis(500);
        self.backend.poll();
    }
}

/// As without AudioSync; the default's next move pins it to that output.
/// Taking the pin off moves no sound that already plays, so the call is
/// pinned to the headset until it plays there.
// covers: S162, S486
#[test]
fn a_call_pinned_as_the_default_came_back_follows_the_output_the_user_picks() {
    let (mut world, apps) = in_a_pinned_call_with_the_default_back();
    world.picks_the_headset();
    world.call_is_left_out(&apps, &render_interface(HEADSET));
    world.backend.move_session(CALL_PID, SPEAKERS, HEADSET);
    world.looks_again();
    world.call_is_left_out(&apps, "");
    world.den_returns();
    assert_eq!(world.console().as_deref(), Some(CABLE));
    world.call_is_left_out(&apps, &render_interface(HEADSET));
}

/// The pick is what ends the switch, so the default never came back.
// covers: S470, S486
#[test]
fn a_pinned_call_follows_the_output_the_user_picks_instead_of_the_silent_one() {
    let (mut world, apps) = in_a_pinned_call();
    world.picks_the_headset();
    world.call_is_left_out(&apps, &render_interface(HEADSET));
    world.backend.move_session(CALL_PID, SPEAKERS, HEADSET);
    world.looks_again();
    world.call_is_left_out(&apps, "");
}

/// The default moves on before the call reached the output picked first,
/// back to the one it was pinned to included.
// covers: S486
#[test]
fn a_call_on_its_way_to_a_picked_output_goes_to_the_next_one_picked() {
    let (mut world, apps) = in_a_pinned_call_with_the_default_back();
    world.picks_the_headset();
    for next in [DESK, SPEAKERS] {
        world.picks(next);
        world.call_is_left_out(&apps, &render_interface(next));
    }
    world.looks_again();
    world.call_is_left_out(&apps, "");
}

// covers: S485, S486
#[test]
fn a_call_that_ends_on_its_way_to_a_picked_output_leaves_no_pin() {
    let (mut world, apps) = in_a_pinned_call_with_the_default_back();
    world.picks_the_headset();
    world.call_is(false);
    world.backend.calls_clock -= Duration::from_secs_f64(HOLD);
    world.backend.poll();
    assert!(world.backend.driver().capture_left_out().is_empty());
    assert_eq!(apps.0.borrow().output("call.exe", Role::Console), "");
    assert!(world.backend.app_redirect.record().is_none());
}

/// Windows tells a playing app only of a change of its output, so the pin is
/// set anew at each look; an app that never follows keeps none.
// covers: S486
#[test]
fn a_call_that_never_reaches_the_picked_output_loses_its_pin_after_five_tries() {
    let (mut world, apps) = in_a_pinned_call_with_the_default_back();
    world.calls.borrow_mut().clear();
    world.picks_the_headset();
    let headset = render_interface(HEADSET);
    let set = format!("set call.exe console {headset}");
    for tries in 1..=5 {
        // One look right after another sets nothing.
        world.backend.poll();
        world.call_is_left_out(&apps, &headset);
        let calls = world.calls.borrow().clone();
        assert_eq!(calls.iter().filter(|call| **call == set).count(), tries);
        world.looks_again();
    }
    world.call_is_left_out(&apps, "");
    world.looks_again();
    world.call_is_left_out(&apps, "");
}

/// The speaker switched off plays again before the call reached the
/// headset: the pin is the running stream's now, and stays.
// covers: S162, S486
#[test]
fn a_call_on_its_way_to_a_picked_output_stays_pinned_there_once_a_speaker_plays() {
    let (mut world, apps) = in_a_pinned_call_with_the_default_back();
    world.picks_the_headset();
    world.den_returns();
    assert_eq!(world.console().as_deref(), Some(CABLE));
    world.backend.move_session(CALL_PID, SPEAKERS, HEADSET);
    for _ in 0..6 {
        world.looks_again();
        world.call_is_left_out(&apps, &render_interface(HEADSET));
    }
}

/// Before the call reached the headset the user moved the app in Windows'
/// volume mixer.
// covers: S486, S509
#[test]
fn a_call_on_its_way_to_a_picked_output_keeps_the_one_the_user_gave_its_app() {
    let (mut world, apps) = in_a_pinned_call_with_the_default_back();
    world.picks_the_headset();
    let own = render_interface(DESK);
    for role in [Role::Console, Role::Multimedia] {
        apps.0.borrow_mut().put("call.exe", role, &own);
    }
    for _ in 0..2 {
        world.looks_again();
        world.call_is_left_out(&apps, &own);
    }
    assert!(world.backend.app_redirect.record().is_none());
}

/// The user's move in the volume mixer holds for the whole call, also when
/// the speaker switched off plays again.
// covers: S486, S509
#[test]
fn a_call_the_user_moved_on_its_way_to_a_picked_output_stays_there_once_a_speaker_plays() {
    let (mut world, apps) = in_a_pinned_call_with_the_default_back();
    world.picks_the_headset();
    let own = render_interface(DESK);
    for role in [Role::Console, Role::Multimedia] {
        apps.0.borrow_mut().put("call.exe", role, &own);
    }
    world.backend.move_session(CALL_PID, SPEAKERS, DESK);
    world.looks_again();
    world.den_returns();
    assert_eq!(world.console().as_deref(), Some(CABLE));
    world.call_is_left_out(&apps, &own);
}

/// The app misses a pin set while it opens its sound again for the new default,
/// so the next one comes 0.3 s later, not at the next regular look.
// covers: S486
#[test]
fn a_call_that_missed_its_pin_to_a_picked_output_is_pinned_again_as_soon_as_that_is_due() {
    let (mut world, apps) = in_a_pinned_call_with_the_default_back();
    assert!(!world.backend.follow_outputs(), "nothing changed");
    world.calls.borrow_mut().clear();
    world.picks_the_headset();
    let headset = render_interface(HEADSET);
    let set = format!("set call.exe console {headset}");
    let pins = |world: &World| {
        world
            .calls
            .borrow()
            .iter()
            .filter(|call| **call == set)
            .count()
    };
    assert!(world.backend.follow_outputs(), "the UI doesn't ask again");
    assert_eq!(pins(&world), 1);
    world.backend.calls_clock -= Duration::from_millis(300);
    assert!(
        !world.backend.follow_outputs(),
        "the regular looks take over"
    );
    assert_eq!(pins(&world), 2);
    world.backend.move_session(CALL_PID, SPEAKERS, HEADSET);
    world.looks_again();
    world.call_is_left_out(&apps, "");
    assert!(!world.backend.follow_outputs(), "the call is there");
    assert_eq!(pins(&world), 2);
}

/// The app has no sound to pin when the next pin is due.
// covers: S486
#[test]
fn a_call_that_fell_silent_on_its_way_to_a_picked_output_is_left_to_the_regular_looks() {
    let (mut world, _apps) = in_a_pinned_call_with_the_default_back();
    world.picks_the_headset();
    world.backend.pause_on(CALL_PID, SPEAKERS);
    world.backend.calls_clock -= Duration::from_millis(500);
    assert!(!world.backend.follow_outputs());
}

/// A look that can't read the default says nothing of where the call belongs.
// covers: S486
#[test]
fn a_call_on_its_way_to_a_picked_output_keeps_its_pin_while_the_default_cant_be_read() {
    let (mut world, apps) = in_a_pinned_call_with_the_default_back();
    world.picks_the_headset();
    world.default.0.borrow_mut().broken = true;
    for _ in 0..2 {
        world.looks_again();
        world.call_is_left_out(&apps, &render_interface(HEADSET));
    }
    world.default.0.borrow_mut().broken = false;
    world.backend.move_session(CALL_PID, SPEAKERS, HEADSET);
    world.looks_again();
    world.call_is_left_out(&apps, "");
}

/// Without AudioSync the app plays on the output the user gave it, whatever
/// the default is.
// covers: S471, S486
#[test]
fn a_call_app_with_an_output_of_its_own_goes_back_to_it_as_another_is_picked() {
    let mut world = World::new();
    let apps = world.with_call_app();
    let own = render_interface(DESK);
    for role in [Role::Console, Role::Multimedia] {
        apps.0.borrow_mut().put("call.exe", role, &own);
    }
    world.backend.connect_output(HEADSET, "Headset");
    world.turn_den_on();
    world.den_is(SpeakerState::Playing);
    world.passes(L);
    world.call_is(true);
    world.call_is_left_out(&apps, &render_interface(SPEAKERS));
    world.turn_den_off();
    world.picks(HEADSET);
    world.call_is_left_out(&apps, &own);
}

/// The computer's speakers left in the call, so another output is the default
/// once the only speaker is switched off: nobody picked that one.
// covers: S162, S486, S509
#[test]
fn a_call_on_the_communications_output_stays_there_as_the_default_comes_back() {
    let (mut world, apps) = in_a_pinned_call();
    {
        let mut fake = world.default.0.borrow_mut();
        fake.endpoints[0].id = DESK.to_owned();
        fake.endpoints[1].communications = true;
    }
    world.backend.disconnect_output(SPEAKERS);
    world.backend.play_on(CALL_PID, CABLE);
    world.backend.follow_outputs();
    world.call_is_left_out(&apps, &render_interface(HEADSET));
    world.turn_den_off();
    assert_eq!(world.console().as_deref(), Some(DESK));
    world.call_is_left_out(&apps, &render_interface(HEADSET));
}

/// One listing misses the silent endpoint and the speakers, so the headset
/// stands in as the default: nobody picked it.
// covers: S469, S486, S509
#[test]
fn a_pinned_call_stays_on_its_output_when_one_listing_misses_it() {
    let (mut world, apps) = in_a_pinned_call();
    let headset = world.default.0.borrow().endpoints[1..2].to_vec();
    let listed = std::mem::replace(&mut world.default.0.borrow_mut().endpoints, headset);
    world.backend.default_checked = None;
    world.backend.follow_outputs();
    assert_eq!(world.console().as_deref(), Some(HEADSET));
    world.default.0.borrow_mut().endpoints = listed;
    world.backend.follow_outputs();
    world.call_is_left_out(&apps, &render_interface(SPEAKERS));
}

// covers: S480, S486
#[cfg(windows)]
#[test]
fn a_call_on_its_way_to_the_output_the_user_picks_is_never_captured() {
    let (mut world, _apps) = in_a_pinned_call_with_the_default_back();
    world.picks_the_headset();
    // Its own stream still plays on the speakers.
    for _ in 0..2 {
        world.backend.check_routing_now();
        let driver = world.backend.driver();
        assert_eq!(
            driver.capture_routes().last(),
            Some(&Some(HEADSET.to_owned()))
        );
        assert_eq!(driver.capture_players(), Some(vec![PLAYER_PID]));
    }
}

/// A call pointed at the computer's speakers while the default is
/// AudioSync's own sink.
fn in_a_pointed_call() -> World {
    let mut world = World::new();
    world.default.0.borrow_mut().by_itself = Some(SPEAKERS.to_owned());
    world.backend.point_streams();
    world.backend.connect_output(HEADSET, "Headset");
    world.backend.add_app(CALL_PID, "call");
    world.backend.play_on(CALL_PID, SPEAKERS);
    world.turn_den_on();
    world.den_is(SpeakerState::Playing);
    world.passes(L);
    world.call_is(true);
    let speakers = Some(SPEAKERS.to_owned());
    assert_eq!(world.backend.pointed_at(CALL_PID), speakers);
    world
}

// covers: S162, S487
#[test]
fn on_linux_a_call_pointed_at_the_old_output_follows_the_one_the_user_picks() {
    let mut world = in_a_pointed_call();
    world.turn_den_off();
    let speakers = Some(SPEAKERS.to_owned());
    assert_eq!(world.backend.pointed_at(CALL_PID), speakers);
    world.picks_the_headset();
    assert_eq!(world.backend.pointed_at(CALL_PID), None);
    assert_eq!(world.backend.driver().capture_left_out(), [CALL_PID]);
}

// covers: S470, S487
#[test]
fn on_linux_a_call_follows_the_output_the_user_picks_instead_of_the_silent_one() {
    let mut world = in_a_pointed_call();
    world.picks_the_headset();
    assert_eq!(world.backend.pointed_at(CALL_PID), None);
    assert_eq!(world.backend.driver().capture_left_out(), [CALL_PID]);
}

/// Nothing is configured, so the system takes the headset plugged in during
/// the call once the only speaker is switched off: nobody picked it.
// covers: S162, S477, S487
#[test]
fn on_linux_a_call_stays_on_its_output_as_the_system_takes_a_new_one() {
    let mut world = in_a_pointed_call();
    world.default.0.borrow_mut().by_itself = Some(HEADSET.to_owned());
    world.turn_den_off();
    world.backend.set_default_output(HEADSET);
    world.backend.follow_outputs();
    assert_eq!(world.console().as_deref(), Some(HEADSET));
    let speakers = Some(SPEAKERS.to_owned());
    assert_eq!(world.backend.pointed_at(CALL_PID), speakers);
    world.default.0.borrow_mut().console = Some(DESK.to_owned());
    world.backend.set_default_output(DESK);
    world.backend.follow_outputs();
    assert_eq!(world.backend.pointed_at(CALL_PID), None);
}
