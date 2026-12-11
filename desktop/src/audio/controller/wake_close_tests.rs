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
