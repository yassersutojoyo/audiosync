// S482, S412 and P142: a loss to a sleep is not a yield, so a speaker the
// sleep cut off is retried at the wake. A receiver that gave up on the
// sleeping sender answers the
// first packet after the wake with a reset, which the sender reports as
// "closed by the receiver" (P249). With the music paused over the sleep the
// policy is Quiet, so the speaker is yielded: let go, listed as in use by
// another device, and not back until music has played for 5 s. Resume
// Playback After Sleep waits for that speaker and never sends play. The Mac
// feeds the same reports to the same rule (core/src/ffi/airplay.rs,
// `takeover`), with no word of the sleep either.

use std::sync::Arc;
use std::time::Duration;

use audiosync_airplay::sender::{SenderEvent, SpeakerEvent, SpeakerState};
use audiosync_airplay::takeover::TakeoverReport;

use super::*;
use crate::audio::airplay::tests::{Call, FakeAirPlay, OPEN_TXT, device, id_of};
use crate::audio::mock::MockBackend;
use crate::audio::pipewire::sleep::tests::FakeBus;
use crate::audio::pipewire::sleep::{SleepCounts, SleepWatch, follow};

#[test]
fn a_receiver_that_dropped_the_session_over_a_sleep_is_retried_not_yielded() {
    dropped_over_a_sleep_is_retried(|backend, notice| backend.notify_power(notice));
}

// The same close on Linux, where the notices come from logind's
// PrepareForSleep through the PipeWire driver's watch.
#[test]
fn a_linux_receiver_that_dropped_the_session_over_a_sleep_is_retried() {
    let counts = Arc::new(SleepCounts::default());
    let mut watch = SleepWatch::new(Arc::clone(&counts));
    dropped_over_a_sleep_is_retried(|backend, notice| {
        let mut bus = FakeBus {
            signals: vec![notice == PowerNotice::Suspend],
            calls: Vec::new(),
        };
        follow(&mut bus, &counts, Duration::ZERO);
        for notice in watch.take() {
            backend.notify_power(notice);
        }
    });
}

fn dropped_over_a_sleep_is_retried(mut notify: impl FnMut(&mut MockBackend, PowerNotice)) {
    let mut backend = MockBackend::empty();
    backend.connect_output("speakers", "Speakers");
    backend.set_output_enabled("speakers", true).unwrap();
    backend.list_outputs().unwrap();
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
    assert!(!backend.on_demand.playing(), "the music is paused");

    notify(&mut backend, PowerNotice::Suspend);
    backend.poll();
    backend.pass_wall_time(Duration::from_secs(3600));
    notify(&mut backend, PowerNotice::Resume);
    let mut events = backend.poll();
    fake.take_calls();

    let report = |report| {
        fake.push(SenderEvent::Speaker {
            key: kitchen.key.clone(),
            event: SpeakerEvent::Takeover(report),
        });
    };
    report(TakeoverReport::ClosedByReceiver);
    events.extend(backend.poll());
    report(TakeoverReport::NoEvidence);
    events.extend(backend.poll());
    events.extend(backend.poll());

    let mut in_sender = true;
    for call in fake.take_calls() {
        match call {
            Call::Add { id: added, .. } if added == id => in_sender = true,
            Call::Remove(removed) if removed == id => in_sender = false,
            _ => {}
        }
    }
    assert!(
        in_sender,
        "the sleep's loss is retried (S412), status {:?}",
        backend.on_demand.status(&id)
    );
    let taken = events
        .iter()
        .any(|event| matches!(event, BackendEvent::SpeakersTaken { ids } if ids.contains(&id)));
    assert!(!taken, "and it is not listed as in use by another device");
}

// The Cast twin: a Google speaker whose session went over the sleep with the
// music paused finds its device idle at the wake and ends Quiet (C141).
// Somebody may be watching another input there, so nothing starts on it
// until sound lasts (S482), and then the start looks first (C150).
// covers: C150, S482
#[test]
fn a_cast_speaker_that_ends_quiet_after_a_sleep_waits_for_lasting_sound() {
    use crate::audio::cast::tests::{FakeCast, KITCHEN, id};
    use audiosync_cast::error::LaunchError;
    use audiosync_cast::host::{AttemptId, HostEvent};
    use audiosync_cast::session::{SessionEnd, SessionError};
    let mut backend = MockBackend::empty();
    backend.connect_output("speakers", "Speakers");
    backend.set_output_enabled("speakers", true).unwrap();
    backend.list_outputs().unwrap();
    let cast = FakeCast::default();
    cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
    backend.set_cast(cast.link());
    backend.poll();
    backend.set_cast_enabled(KITCHEN, true).unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    assert!(cast.state().quiet, "the music is paused");

    backend.notify_power(PowerNotice::Suspend);
    backend.poll();
    backend.pass_wall_time(Duration::from_secs(3600));
    backend.notify_power(PowerNotice::Resume);
    let mut events = backend.poll();
    let attempt = cast.state().next;
    cast.report(HostEvent::Ended {
        attempt: AttemptId(attempt),
        device: id(KITCHEN),
        end: SessionEnd::Failed(SessionError::Launch(LaunchError::Quiet)),
    });
    events.extend(backend.poll());
    events.extend(backend.poll());

    assert!(matches!(
        backend.on_demand.status(&KITCHEN.to_owned()),
        Some(on_demand::Status::Waiting { .. })
    ));
    let waits = events
        .iter()
        .any(|event| matches!(event, BackendEvent::SpeakersTaken { ids } if ids.contains(KITCHEN)));
    assert!(waits, "its row says it waits");

    let base = Instant::now();
    let poll = Duration::from_millis(500);
    for k in 1..=80u32 {
        if k > 20 {
            backend.feed_capture_level(480, 0.1);
        }
        backend.feed_on_demand(base + poll * k);
        let starts = if k > 30 { 2 } else { 1 };
        assert_eq!(cast.state().started.len(), starts, "poll {k}");
    }

    // That start looks at the TV first, where somebody watches a film: the
    // sound that runs on asks nothing more of it.
    assert_eq!(cast.state().clicked, [true, false]);
    let attempt = cast.state().next;
    cast.report(HostEvent::Ended {
        attempt: AttemptId(attempt),
        device: id(KITCHEN),
        end: SessionEnd::Failed(SessionError::Launch(LaunchError::InUse(
            "active input true, standby absent, app 2C6A6E3D".to_owned(),
        ))),
    });
    // `base` runs ahead of the clock a poll of the backend would read.
    backend.cast.as_mut().expect("the Cast sender").poll();
    for k in 81..=160u32 {
        backend.feed_capture_level(480, 0.1);
        backend.feed_on_demand(base + poll * k);
    }
    assert_eq!(cast.state().started.len(), 2, "the film was cut");
    assert!(matches!(
        backend.on_demand.status(&KITCHEN.to_owned()),
        Some(on_demand::Status::Waiting { .. })
    ));
}

// The computer wakes, sound starts and the Cast sender finds a film on the
// TV: that answer holds for the sound that runs on.
// covers: C152, S482
#[test]
fn a_tv_found_in_use_right_after_a_wake_is_not_asked_again_by_the_same_sound() {
    use crate::audio::cast::tests::{FakeCast, KITCHEN, id};
    use audiosync_cast::error::LaunchError;
    use audiosync_cast::host::{AttemptId, HostEvent};
    use audiosync_cast::session::{SessionEnd, SessionError};
    for error in [
        LaunchError::InUse("active input false".to_owned()),
        LaunchError::Standby("standby true".to_owned()),
    ] {
        let mut backend = MockBackend::empty();
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.notify_power(PowerNotice::Suspend);
        backend.poll();
        backend.pass_wall_time(Duration::from_secs(3600));
        backend.notify_power(PowerNotice::Resume);
        backend.poll();

        let base = Instant::now();
        let poll = Duration::from_millis(500);
        for k in 1..=60u32 {
            if k == 10 {
                let attempt = cast.state().next;
                cast.report(HostEvent::Ended {
                    attempt: AttemptId(attempt),
                    device: id(KITCHEN),
                    end: SessionEnd::Failed(SessionError::Launch(error.clone())),
                });
                // `base` runs ahead of the clock a poll of the backend would read.
                backend.cast.as_mut().expect("the Cast sender").poll();
            }
            // The first 3 s stay silent, so the sound is fresh.
            if k > 6 {
                backend.feed_capture_level(480, 0.1);
            }
            backend.feed_on_demand(base + poll * k);
        }
        assert_eq!(cast.state().started.len(), 1, "{error}");
        assert!(matches!(
            backend.on_demand.status(&KITCHEN.to_owned()),
            Some(on_demand::Status::Waiting { .. })
        ));
    }
}
