// S481 and S482 on Windows and Linux: the controller feeds the policy once
// per 500 ms poll and learns of switches by comparing polls.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use audiosync_airplay::sender::{SenderEvent, SpeakerEvent, SpeakerState};
use audiosync_airplay::takeover::TakeoverReport;

use super::*;
use crate::audio::airplay::tests::{Call, FakeAirPlay, OPEN_TXT, device, id_of};
use crate::audio::mock::MockBackend;

// Windows' 4.36 s sign-in sound starting just before a poll ends covers 10
// polls, 5.0 s of windows if each takes that poll's peak; it stays Quiet.
// covers: S481
#[test]
fn a_four_and_a_third_second_sound_is_not_lasting_sound() {
    let mut backend = MockBackend::empty();
    backend.start(&SourceId::WholeSystem).unwrap();
    let base = Instant::now();
    let poll = Duration::from_millis(500);
    backend.feed_on_demand(base);
    let (start, end) = (0.45, 4.81);
    for k in 1..=24u32 {
        let (from, to) = (f64::from(k - 1) * 0.5, f64::from(k) * 0.5);
        if from < end && to > start {
            backend.feed_capture_level(480, 0.1);
        }
        backend.feed_on_demand(base + poll * k);
        assert!(
            !backend.on_demand.playing(),
            "a 4.36 s sound counts as lasting sound at poll {k}"
        );
    }
}

fn taken(events: &[BackendEvent]) -> Option<BTreeSet<String>> {
    events.iter().rev().find_map(|event| match event {
        BackendEvent::SpeakersTaken { ids } => Some(ids.clone()),
        _ => None,
    })
}

// The user's off and on inside one poll brings a taken AirPlay speaker back.
// covers: S482
#[test]
fn an_off_and_on_between_two_polls_brings_a_taken_airplay_speaker_back() {
    let mut backend = MockBackend::empty();
    let fake = FakeAirPlay::new();
    backend.set_airplay(fake.link(), None);
    let kitchen = device(1, "Kitchen", OPEN_TXT);
    let id = id_of(&kitchen);
    fake.appear(&kitchen);
    backend.poll();
    backend.set_airplay_enabled(&id, true).unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    fake.state(&kitchen, SpeakerState::Playing);
    backend.poll();

    fake.push(SenderEvent::Speaker {
        key: kitchen.key.clone(),
        event: SpeakerEvent::Takeover(TakeoverReport::Taken { group: None }),
    });
    let mut events = backend.poll();
    events.extend(backend.poll());
    assert_eq!(taken(&events), Some(BTreeSet::from([id.clone()])));
    fake.take_calls();

    backend.set_airplay_enabled(&id, false).unwrap();
    backend.set_airplay_enabled(&id, true).unwrap();
    let mut events = backend.poll();
    events.extend(backend.poll());

    let added = fake
        .take_calls()
        .iter()
        .any(|call| matches!(call, Call::Add { id: added, .. } if *added == id));
    assert!(added, "the user's off and on starts a new session");
    assert_eq!(
        taken(&events),
        Some(BTreeSet::new()),
        "and the row no longer reads as in use by another device"
    );
}

// The Cast twin: an off and on inside one poll brings a Cast speaker left
// waiting for sound back.
// covers: S482
#[test]
fn an_off_and_on_between_two_polls_brings_a_waiting_cast_speaker_back() {
    use crate::audio::cast::tests::{FakeCast, KITCHEN, id};
    use audiosync_cast::error::LaunchError;
    use audiosync_cast::host::{AttemptId, HostEvent};
    use audiosync_cast::session::{SessionEnd, SessionError};
    let mut backend = MockBackend::empty();
    let cast = FakeCast::default();
    cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
    backend.set_cast(cast.link());
    backend.poll();
    backend.set_cast_enabled(KITCHEN, true).unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    let attempt = cast.state().next;
    cast.report(HostEvent::Ended {
        attempt: AttemptId(attempt),
        device: id(KITCHEN),
        end: SessionEnd::Failed(SessionError::Launch(LaunchError::Quiet)),
    });
    let mut events = backend.poll();
    events.extend(backend.poll());
    assert_eq!(taken(&events), Some(BTreeSet::from([KITCHEN.to_owned()])));

    backend.set_cast_enabled(KITCHEN, false).unwrap();
    backend.set_cast_enabled(KITCHEN, true).unwrap();
    let mut events = backend.poll();
    events.extend(backend.poll());

    assert_eq!(
        backend.on_demand.status(&KITCHEN.to_owned()),
        Some(Status::Active),
        "the user's off and on starts a new session"
    );
    assert_eq!(
        taken(&events),
        Some(BTreeSet::new()),
        "and the row no longer reads as in use by another device"
    );
}

// Lasting sound starts a waiting Cast speaker while the computer's own network
// is down, and is over before the network is back. The start goes on until
// then and ends quiet, so no TV starts into silence. The next sound starts the
// TV, which is looked at first, or the user's click does at once.
// covers: C80, C151, S482
#[test]
fn a_cast_start_over_a_lost_network_goes_on_and_then_waits_for_sound_or_a_click() {
    use crate::audio::cast::tests::{FakeCast, KITCHEN, connect_failed, id, network_down};
    use audiosync_cast::error::LaunchError;
    use audiosync_cast::host::{AttemptId, HostEvent};
    use audiosync_cast::session::{SessionEnd, SessionError};
    for click in [false, true] {
        let mut backend = MockBackend::empty();
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        let quiet_end = |backend: &mut MockBackend| {
            let attempt = cast.state().next;
            cast.report(HostEvent::Ended {
                attempt: AttemptId(attempt),
                device: id(KITCHEN),
                end: SessionEnd::Failed(SessionError::Launch(LaunchError::Quiet)),
            });
            backend.poll();
            backend.poll();
        };
        quiet_end(&mut backend);
        let base = Instant::now();
        let poll = Duration::from_millis(500);
        let feed = |backend: &mut MockBackend, polls: std::ops::RangeInclusive<u32>, sound| {
            for k in polls {
                if sound {
                    backend.feed_capture_level(480, 0.1);
                }
                backend.feed_on_demand(base + poll * k);
            }
        };
        feed(&mut backend, 1..=10, false);
        feed(&mut backend, 11..=22, true);
        feed(&mut backend, 23..=60, false);
        assert_eq!(cast.state().started.len(), 2, "the sound asked for a start");
        assert!(!backend.on_demand.playing(), "and it is over");

        let attempt = cast.state().next;
        let stops = cast.state().stops;
        for _ in 0..20 {
            cast.report(connect_failed(attempt, KITCHEN, network_down()));
        }
        backend.poll();
        assert_eq!(
            cast.state().stops,
            stops,
            "it goes on while the network is down"
        );
        assert!(cast.state().quiet, "which the sender reads before a launch");

        quiet_end(&mut backend);
        feed(&mut backend, 61..=80, false);
        assert_eq!(cast.state().started.len(), 2, "nothing starts into silence");
        if click {
            backend.set_cast_enabled(KITCHEN, false).unwrap();
            backend.set_cast_enabled(KITCHEN, true).unwrap();
        } else {
            feed(&mut backend, 81..=92, true);
        }
        assert_eq!(cast.state().clicked[1..], [false, click]);
    }
}

// A zone click while streaming is off switches a Cast member that is already
// on again, which the Mac takes as picking it again: the sender starts it and
// the policy holds it Active (`CastModel.turnOn`, `syncCast`). Here the
// sender starts it too, so the policy must not keep it waiting.
// covers: S482
#[test]
fn a_waiting_cast_speaker_picked_again_by_a_zone_click_is_active_as_on_the_mac() {
    use crate::audio::cast::tests::{FakeCast, KITCHEN, id};
    use audiosync_cast::error::LaunchError;
    use audiosync_cast::host::{AttemptId, HostEvent};
    use audiosync_cast::session::{SessionEnd, SessionError};
    let mut backend = MockBackend::empty();
    let cast = FakeCast::default();
    cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
    backend.set_cast(cast.link());
    backend.poll();
    backend.set_cast_enabled(KITCHEN, true).unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    let attempt = cast.state().next;
    cast.report(HostEvent::Ended {
        attempt: AttemptId(attempt),
        device: id(KITCHEN),
        end: SessionEnd::Failed(SessionError::Launch(LaunchError::Quiet)),
    });
    backend.poll();
    backend.poll();
    assert!(!backend.on_demand_taken.is_empty());
    backend.stop();

    backend.set_cast_enabled(KITCHEN, true).unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    let mut events = backend.poll();
    events.extend(backend.poll());

    assert_eq!(
        backend.on_demand.status(&KITCHEN.to_owned()),
        Some(Status::Active),
        "the pick starts a new session, so the policy holds it Active"
    );
    assert_eq!(
        taken(&events),
        Some(BTreeSet::new()),
        "and the row no longer reads as in use by another device"
    );
}

/// Feeds 3 s of silence, then 7 s of sound, as polls from `base` would.
pub(super) fn silence_then_music(backend: &mut MockBackend, base: Instant) {
    backend.feed_on_demand(base);
    for k in 1..=20u32 {
        if k > 6 {
            backend.feed_capture_level(480, 0.1);
        }
        backend.feed_on_demand(base + Duration::from_millis(500) * k);
    }
    assert!(backend.on_demand.playing());
}

// A browse finds the speaker added by address while it waits for sound: it is
// the same speaker, so the next music still brings it back.
// covers: S482
#[test]
fn a_waiting_cast_speaker_added_by_address_plays_again_once_a_browse_found_it() {
    use crate::audio::cast::tests::{FakeCast, KITCHEN, id};
    use audiosync_cast::error::LaunchError;
    use audiosync_cast::host::{AttemptId, HostEvent};
    use audiosync_cast::session::{SessionEnd, SessionError};
    let address = CastAddress::parse("192.0.2.30").expect("an address");
    let mut backend = MockBackend::empty();
    let cast = FakeCast::default();
    backend.set_cast(cast.link());
    backend.cast.as_mut().expect("a sender").set_probe(|_| true);
    backend.add_cast_address(address.clone());
    let typed = address.device_id();
    backend.set_cast_enabled(&typed.to_string(), true).unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while cast.state().started.is_empty() && Instant::now() < deadline {
        backend.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(cast.state().started, [typed]);
    let attempt = cast.state().next;
    cast.report(HostEvent::Ended {
        attempt: AttemptId(attempt),
        device: typed,
        end: SessionEnd::Failed(SessionError::Launch(LaunchError::Quiet)),
    });
    backend.poll();
    backend.poll();
    cast.announce_at(
        KITCHEN,
        "Kitchen",
        audiosync_cast::discovery::DEVICE_PORT,
        std::net::Ipv4Addr::new(192, 0, 2, 30),
    );
    backend.poll();
    backend.poll();
    assert_eq!(backend.cast_enabled().as_deref(), Some(KITCHEN));
    assert_eq!(cast.state().started, [typed], "nothing plays yet");

    silence_then_music(&mut backend, Instant::now());
    backend.poll();

    assert_eq!(cast.state().started, [typed, id(KITCHEN)]);
}

// The TV answers a start nobody asked for with an app of its own, then with
// standby: each time it waits, sound that runs on asks nothing, and only
// fresh lasting sound asks it again.
// covers: C152, S482
#[test]
fn a_tv_found_in_use_or_in_standby_is_asked_again_by_fresh_sound_only() {
    use crate::audio::cast::tests::{FakeCast, KITCHEN, id};
    use audiosync_cast::error::LaunchError;
    use audiosync_cast::host::{AttemptId, HostEvent};
    use audiosync_cast::session::{SessionEnd, SessionError};
    let mut backend = MockBackend::empty();
    let cast = FakeCast::default();
    cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
    backend.set_cast(cast.link());
    backend.poll();
    backend.set_cast_enabled(KITCHEN, true).unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    let poll = Duration::from_millis(500);
    let mut at = Instant::now();
    let said = || "active input true, standby absent, app 2C6A6E3D".to_owned();
    for (round, error) in [LaunchError::InUse(said()), LaunchError::Standby(said())]
        .into_iter()
        .enumerate()
    {
        let started = round + 1;
        assert_eq!(cast.state().started.len(), started);
        let attempt = AttemptId(cast.state().next);
        cast.report(HostEvent::Ended {
            attempt,
            device: id(KITCHEN),
            end: SessionEnd::Failed(SessionError::Launch(error)),
        });
        // `at` runs ahead of the clock a poll of the backend would read.
        let events = backend.cast.as_mut().expect("the Cast sender").poll();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, BackendEvent::CastFailed { .. })),
            "a notice"
        );
        backend.feed_on_demand(at);
        assert!(
            matches!(
                backend.on_demand.status(&KITCHEN.to_owned()),
                Some(Status::Waiting { .. })
            ),
            "not waiting"
        );
        let mut feed = |seconds: u32, level: f32| {
            for _ in 0..seconds * 2 {
                at += poll;
                if level > 0.0 {
                    backend.feed_capture_level(480, level);
                }
                backend.feed_on_demand(at);
            }
        };
        feed(20, 0.1);
        assert_eq!(cast.state().started.len(), started, "sound that runs on");
        feed(4, 0.0);
        feed(20, 0.1);
        assert_eq!(cast.state().started.len(), started + 1, "fresh sound");
        assert_eq!(cast.state().clicked.last(), Some(&false));
    }
}

/// Polls the backend twice a second for `seconds`, with music or silence.
fn run_for(backend: &mut MockBackend, at: &mut Instant, seconds: u32, sound: bool) {
    // `at` runs ahead of the clock a poll of the backend would read.
    backend.cast.as_mut().expect("the Cast sender").poll();
    for _ in 0..seconds * 2 {
        *at += Duration::from_millis(500);
        if sound {
            backend.feed_capture_level(480, 0.1);
        }
        backend.feed_on_demand(*at);
    }
}

// A TV that sleeps during a pause leaves the network. It comes back let go,
// and only sound that lasts starts it, which looks at it first.
// covers: C150, S339, S482
#[test]
fn a_tv_let_go_while_quiet_plays_again_with_the_sound_once_it_is_back_on_the_network() {
    use crate::audio::cast::tests::{FakeCast, KITCHEN, id};
    use audiosync_cast::discovery::DEVICE_PORT;
    use audiosync_cast::error::LaunchError;
    use audiosync_cast::host::{AttemptId, HostEvent};
    use audiosync_cast::session::{SessionEnd, SessionError};
    for (meanwhile, at_return) in [(false, false), (true, false), (true, true)] {
        let case = format!("sound meanwhile {meanwhile}, at its return {at_return}");
        let mut backend = MockBackend::empty();
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        let end = |error| {
            let attempt = AttemptId(cast.state().next);
            cast.report(HostEvent::Ended {
                attempt,
                device: id(KITCHEN),
                end: SessionEnd::Failed(SessionError::Launch(error)),
            });
        };
        end(LaunchError::Quiet);
        let mut at = Instant::now();
        run_for(&mut backend, &mut at, 5, false);
        cast.withdraw(KITCHEN, "Kitchen");
        run_for(&mut backend, &mut at, 20, meanwhile);
        assert_eq!(cast.state().started.len(), 1, "{case}: off the network");
        if !at_return {
            run_for(&mut backend, &mut at, 20, false);
        }
        cast.announce(KITCHEN, "Kitchen", DEVICE_PORT);
        if !at_return {
            run_for(&mut backend, &mut at, 60, false);
            assert_eq!(cast.state().started.len(), 1, "{case}: with no sound");
        }
        run_for(&mut backend, &mut at, 8, true);
        assert_eq!(cast.state().clicked, [true, false], "{case}");

        end(LaunchError::InUse("app 2C6A6E3D".to_owned()));
        run_for(&mut backend, &mut at, 30, true);
        assert_eq!(cast.state().started.len(), 2, "{case}: a film runs on it");
    }
}

// The router restarts while music plays, and the TV is back a minute after
// the computer. It plays with that music once it is announced again; one that
// stays listed and never answers is tried with each new sound only.
// covers: C80, S339, S482
#[test]
fn a_listed_tv_that_never_answers_is_tried_with_each_new_sound_only_and_plays_once_it_is_back() {
    use crate::audio::cast::tests::{FakeCast, KITCHEN, connect_failed, id};
    use audiosync_cast::discovery::DEVICE_PORT;
    use audiosync_cast::error::{ConnectError, LaunchError};
    use audiosync_cast::host::{AttemptId, HostEvent};
    use audiosync_cast::session::{SessionEnd, SessionError};
    let mut backend = MockBackend::empty();
    let cast = FakeCast::default();
    cast.announce(KITCHEN, "Kitchen", DEVICE_PORT);
    backend.set_cast(cast.link());
    backend.poll();
    backend.set_cast_enabled(KITCHEN, true).unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    cast.report(HostEvent::Ended {
        attempt: AttemptId(1),
        device: id(KITCHEN),
        end: SessionEnd::Failed(SessionError::Launch(LaunchError::Quiet)),
    });
    let mut at = Instant::now();
    run_for(&mut backend, &mut at, 5, false);
    for started in 2..5 {
        run_for(&mut backend, &mut at, 8, true);
        assert_eq!(cast.state().started.len(), started, "new sound");
        for _ in 0..3 {
            let attempt = cast.state().next;
            cast.report(connect_failed(attempt, KITCHEN, ConnectError::NoStatus));
        }
        run_for(&mut backend, &mut at, 120, true);
        let speakers = backend.cast.as_ref().expect("the Cast sender");
        assert_eq!(speakers.enabled_id().as_deref(), Some(KITCHEN));
        assert_eq!(cast.state().started.len(), started, "sound that runs on");
        run_for(&mut backend, &mut at, 4, false);
    }
    run_for(&mut backend, &mut at, 8, true);
    for _ in 0..3 {
        let attempt = cast.state().next;
        cast.report(connect_failed(attempt, KITCHEN, ConnectError::NoStatus));
    }
    run_for(&mut backend, &mut at, 30, true);
    cast.withdraw(KITCHEN, "Kitchen");
    run_for(&mut backend, &mut at, 30, true);
    assert_eq!(cast.state().started.len(), 5, "off the network");
    cast.announce(KITCHEN, "Kitchen", DEVICE_PORT);
    run_for(&mut backend, &mut at, 1, true);
    assert_eq!(cast.state().started.len(), 6, "back while music plays");
    assert_eq!(cast.state().clicked[1..], [false; 5]);
}

/// Kitchen is on next to a desk output and stays listed while the router
/// restarts: the start that the music asked for got no answer three times,
/// and the music plays on.
fn a_tv_with_no_answer() -> (MockBackend, crate::audio::cast::tests::FakeCast, Instant) {
    use crate::audio::cast::tests::{FakeCast, KITCHEN, connect_failed};
    use audiosync_cast::error::{ConnectError, LaunchError};
    let mut backend = MockBackend::empty();
    backend.connect_output("desk", "Desk");
    let cast = FakeCast::default();
    cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
    backend.set_cast(cast.link());
    backend.poll();
    backend.set_output_enabled("desk", true).unwrap();
    backend.set_cast_enabled(KITCHEN, true).unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    cast.report(tv_ends(1, LaunchError::Quiet));
    let mut at = Instant::now();
    run_for(&mut backend, &mut at, 5, false);
    run_for(&mut backend, &mut at, 8, true);
    assert_eq!(cast.state().clicked, [true, false]);
    for _ in 0..3 {
        cast.report(connect_failed(2, KITCHEN, ConnectError::NoStatus));
    }
    let events = backend.cast.as_mut().expect("the Cast sender").poll();
    assert!(!events.iter().any(is_a_notice), "{events:?}");
    run_for(&mut backend, &mut at, 60, true);
    assert_eq!(cast.state().started.len(), 2);
    assert_eq!(cast.state().stops, 0, "its start goes on asking");
    let kitchen = tv(&backend);
    assert!(kitchen.enabled && kitchen.away, "{kitchen:?}");
    (backend, cast, at)
}

fn tv_ends(
    attempt: u64,
    error: audiosync_cast::error::LaunchError,
) -> audiosync_cast::host::HostEvent {
    use audiosync_cast::session::{SessionEnd, SessionError};
    audiosync_cast::host::HostEvent::Ended {
        attempt: audiosync_cast::host::AttemptId(attempt),
        device: crate::audio::cast::tests::id(crate::audio::cast::tests::KITCHEN),
        end: SessionEnd::Failed(SessionError::Launch(error)),
    }
}

fn is_a_notice(event: &BackendEvent) -> bool {
    matches!(event, BackendEvent::CastFailed { .. })
}

fn tv(backend: &MockBackend) -> CastInfo {
    let speakers = backend.cast_speakers();
    speakers.into_iter().next().expect("Kitchen is listed")
}

// The TV is back before its records lapse, and the music never paused.
// covers: C80, S339, S482
#[test]
fn a_listed_tv_that_gave_no_answer_joins_the_music_once_it_answers() {
    use crate::audio::backend::CastStatus;
    use crate::audio::cast::tests::{KITCHEN, id};
    let (mut backend, cast, mut at) = a_tv_with_no_answer();
    cast.report(audiosync_cast::host::HostEvent::Session {
        attempt: audiosync_cast::host::AttemptId(2),
        device: id(KITCHEN),
        event: audiosync_cast::session::SessionEvent::Playing,
    });
    run_for(&mut backend, &mut at, 30, true);
    let kitchen = tv(&backend);
    assert!(kitchen.enabled && !kitchen.away, "{kitchen:?}");
    assert_eq!(kitchen.status, CastStatus::Playing);
    assert_eq!(backend.on_demand_taken, BTreeSet::new());

    run_for(&mut backend, &mut at, 4, false);
    run_for(&mut backend, &mut at, 30, true);
    assert_eq!(cast.state().started.len(), 2, "one start, new sound or not");
    assert_eq!(cast.state().stops, 0);
}

// covers: C150, C152, S339, S482
#[test]
fn a_listed_tv_that_gave_no_answer_waits_when_it_is_back_in_use_or_in_standby() {
    use audiosync_cast::error::LaunchError;
    let said = || "active input true, app 2C6A6E3D".to_owned();
    for error in [LaunchError::InUse(said()), LaunchError::Standby(said())] {
        let standby = matches!(error, LaunchError::Standby(_));
        let (mut backend, cast, mut at) = a_tv_with_no_answer();
        cast.report(tv_ends(2, error));
        let events = backend.cast.as_mut().expect("the Cast sender").poll();
        assert!(!events.iter().any(is_a_notice), "{events:?}");
        run_for(&mut backend, &mut at, 60, true);
        let kitchen = tv(&backend);
        assert!(kitchen.enabled && !kitchen.away, "{kitchen:?}");
        assert_eq!(kitchen.standby, standby);
        assert_eq!(backend.on_demand_taken.len(), 1);
        assert_eq!(cast.state().started.len(), 2, "a film runs on it");

        run_for(&mut backend, &mut at, 4, false);
        run_for(&mut backend, &mut at, 8, true);
        assert_eq!(cast.state().clicked, [true, false, false], "new sound");
    }
}

// covers: C80, S339
#[test]
fn a_listed_tv_that_never_answers_gets_no_notice_and_leaves_the_other_speaker_alone() {
    use crate::audio::cast::tests::{KITCHEN, connect_failed};
    use audiosync_cast::error::ConnectError;
    let (mut backend, cast, mut at) = a_tv_with_no_answer();
    backend.poll();
    let row = tv(&backend);
    let started = backend.driver.renderers_started().len();
    for _ in 0..20 {
        cast.report(connect_failed(2, KITCHEN, ConnectError::NoStatus));
        run_for(&mut backend, &mut at, 30, true);
        let events = backend.poll();
        assert!(!events.iter().any(is_a_notice), "{events:?}");
    }
    assert_eq!(tv(&backend), row);
    assert_eq!(backend.driver.renderers_started().len(), started);
    assert_eq!(backend.driver.renderers_running(), 1);
    assert_eq!(cast.state().started.len(), 2);

    run_for(&mut backend, &mut at, 20, false);
    run_for(&mut backend, &mut at, 60, false);
    assert_eq!(cast.state().stops, 1, "nothing asks for it in silence");
    assert_eq!(cast.state().started.len(), 2);
    run_for(&mut backend, &mut at, 8, true);
    assert_eq!(cast.state().clicked, [true, false, false], "new sound");
}

// covers: C80, S339
#[test]
fn a_listed_tv_that_gave_no_answer_is_asked_no_more_once_it_is_off_or_the_stream_stops() {
    use crate::audio::cast::tests::KITCHEN;
    for off in [true, false] {
        let (mut backend, cast, mut at) = a_tv_with_no_answer();
        if off {
            backend.set_cast_enabled(KITCHEN, false).unwrap();
        } else {
            backend.stop();
        }
        assert_eq!(cast.state().stops, 1);
        run_for(&mut backend, &mut at, 60, off);
        assert_eq!(cast.state().started.len(), 2, "off {off}");
        assert_eq!(tv(&backend).away, !off);
    }
}
