// S482, P249: a receiver that closes while music plays, with no evidence of
// another sender, is retried once its evidence window ends. A stereo pair or
// a group has one window per member, so the sender reports "no evidence"
// once per member. Each report starts that member again and nothing else,
// whether one poll takes both or a poll falls between the two.

use std::time::Instant;

use audiosync_airplay::discovery::Device;
use audiosync_airplay::sender::{SenderEvent, SpeakerEvent, SpeakerState};
use audiosync_airplay::takeover::TakeoverReport;

use super::*;
use crate::audio::airplay::speaker_id;
use crate::audio::airplay::tests::{Call, FakeAirPlay, stereo_pair};
use crate::audio::mock::MockBackend;

/// Whether each member is started again, and the pair never let go, after both
/// members' windows ended with no evidence, the reports taken in one poll or in
/// two.
fn pair_plays_again(one_poll: bool) -> bool {
    let mut backend = MockBackend::empty();
    let fake = FakeAirPlay::new();
    fake.set_airplay2(true);
    backend.set_airplay(fake.link(), None);
    let (pair, left, right) = stereo_pair();
    let id = pair.id.to_string();
    fake.appear_in(&left, &pair);
    fake.appear_in(&right, &pair);
    fake.target(&pair);
    backend.poll();
    backend.set_airplay_enabled(&id, true).unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    fake.state(&left, SpeakerState::Playing);
    fake.state(&right, SpeakerState::Playing);
    backend.poll();

    // Six seconds of music up to now: the policy is Playing (S481).
    let now = backend.on_demand_now(Instant::now());
    for n in (0..60).rev() {
        backend.on_demand.window(0.1, now - f64::from(n) * 0.1);
    }
    assert!(backend.on_demand.playing());

    let report = |device: &Device, report| {
        fake.push(SenderEvent::Speaker {
            key: device.key.clone(),
            event: SpeakerEvent::Takeover(report),
        });
    };
    report(&left, TakeoverReport::ClosedByReceiver);
    report(&right, TakeoverReport::ClosedByReceiver);
    backend.poll();
    assert_eq!(
        backend.on_demand.status(&id),
        Some(Status::Closed { playing: true })
    );
    fake.take_calls();

    report(&left, TakeoverReport::NoEvidence);
    if !one_poll {
        backend.poll();
    }
    report(&right, TakeoverReport::NoEvidence);
    backend.poll();
    backend.poll();
    assert_eq!(backend.on_demand.status(&id), Some(Status::Active));

    let calls = fake.take_calls();
    let retried = [&left, &right].map(|device| Call::RetryClosed(speaker_id(&device.key)));
    let removed = Call::RemoveTarget(id);
    retried.iter().all(|call| calls.contains(call)) && !calls.contains(&removed)
}

#[test]
fn a_pair_closed_while_playing_is_retried_after_both_members_report_no_evidence() {
    assert!(pair_plays_again(true), "control: both reports in one poll");
    assert!(
        pair_plays_again(false),
        "a poll between the two reports: the pair is let go for good while Active"
    );
}

// One member's receiver closes (a HomePod restarts) while its partner plays
// on: only the closed member is started again (P181, P249, S482).
// covers: P181, P249, S482
#[test]
fn a_pair_member_that_plays_on_is_left_alone_when_its_partner_is_retried() {
    let mut backend = MockBackend::empty();
    let fake = FakeAirPlay::new();
    fake.set_airplay2(true);
    backend.set_airplay(fake.link(), None);
    let (pair, left, right) = stereo_pair();
    let id = pair.id.to_string();
    fake.appear_in(&left, &pair);
    fake.appear_in(&right, &pair);
    fake.target(&pair);
    backend.poll();
    backend.set_airplay_enabled(&id, true).unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    fake.state(&left, SpeakerState::Playing);
    fake.state(&right, SpeakerState::Playing);
    backend.poll();

    let now = backend.on_demand_now(Instant::now());
    for n in (0..60).rev() {
        backend.on_demand.window(0.1, now - f64::from(n) * 0.1);
    }
    assert!(backend.on_demand.playing());
    fake.take_calls();

    for report in [TakeoverReport::ClosedByReceiver, TakeoverReport::NoEvidence] {
        fake.push(SenderEvent::Speaker {
            key: left.key.clone(),
            event: SpeakerEvent::Takeover(report),
        });
        backend.poll();
    }
    backend.poll();
    assert_eq!(backend.on_demand.status(&id), Some(Status::Active));

    let calls = fake.take_calls();
    let retry = Call::RetryClosed(speaker_id(&left.key));
    assert!(calls.contains(&retry), "the closed member is started again");
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, Call::RemoveTarget(removed) if *removed == id)),
        "the member that never dropped is torn down with the pair: {calls:?}"
    );
}

/// A stereo pair on and playing while nothing sounds, its calls so far
/// forgotten: the backend, its sender, the pair's ID and its members.
fn quiet_pair() -> (MockBackend, FakeAirPlay, String, [Device; 2]) {
    let mut backend = MockBackend::empty();
    let fake = FakeAirPlay::new();
    fake.set_airplay2(true);
    backend.set_airplay(fake.link(), None);
    let (pair, left, right) = stereo_pair();
    let id = pair.id.to_string();
    fake.appear_in(&left, &pair);
    fake.appear_in(&right, &pair);
    fake.target(&pair);
    backend.poll();
    backend.set_airplay_enabled(&id, true).unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    fake.state(&left, SpeakerState::Playing);
    fake.state(&right, SpeakerState::Playing);
    backend.poll();
    fake.take_calls();
    (backend, fake, id, [left, right])
}

/// The pair of [`quiet_pair`], playing music for 6 s.
fn playing_pair() -> (MockBackend, FakeAirPlay, String, [Device; 2]) {
    let (mut backend, fake, id, members) = quiet_pair();
    let now = backend.on_demand_now(Instant::now());
    for n in (0..60).rev() {
        backend.on_demand.window(0.1, now - f64::from(n) * 0.1);
    }
    assert!(backend.on_demand.playing());
    (backend, fake, id, members)
}

/// `device` reports `report`, taken in by a poll of its own.
fn reported(
    backend: &mut MockBackend,
    fake: &FakeAirPlay,
    device: &Device,
    report: TakeoverReport,
) {
    fake.push(SenderEvent::Speaker {
        key: device.key.clone(),
        event: SpeakerEvent::Takeover(report),
    });
    backend.poll();
}

// Right's receiver closes while Left's window still runs: Left's end starts
// Left, and Right is not started inside its own window.
// covers: P181, P249, S482
#[test]
fn a_pair_member_in_its_own_window_is_not_started_with_its_partner() {
    let (mut backend, fake, pair, [left, right]) = playing_pair();
    for device in [&left, &right] {
        reported(
            &mut backend,
            &fake,
            device,
            TakeoverReport::ClosedByReceiver,
        );
    }
    reported(&mut backend, &fake, &left, TakeoverReport::NoEvidence);
    backend.poll();
    let calls = fake.take_calls();
    assert!(
        !calls.iter().any(|call| matches!(
            call,
            Call::AddTarget { id, .. } | Call::RemoveTarget(id) if *id == pair
        )),
        "the pair starts whole, Right inside its window: {calls:?}"
    );
    let retry = |device: &Device| Call::RetryClosed(speaker_id(&device.key));
    assert!(calls.contains(&retry(&left)) && !calls.contains(&retry(&right)));
}

// Left closes with no evidence while nothing plays, and one short sound
// follows inside its window: Left is started again only while Right plays that
// sound. With Right closed too, or dropped, the pair is let go.
// covers: P181, S482
#[test]
fn a_short_sound_starts_a_closed_member_again_only_while_its_partner_plays() {
    let closed = SpeakerEvent::Takeover(TakeoverReport::ClosedByReceiver);
    let dropped = SpeakerEvent::State(SpeakerState::Retrying { at: Instant::now() });
    for right_event in [None, Some(closed), Some(dropped)] {
        let (mut backend, fake, pair, [left, right]) = quiet_pair();
        reported(&mut backend, &fake, &left, TakeoverReport::ClosedByReceiver);
        if let Some(event) = right_event.clone() {
            let key = right.key.clone();
            fake.push(SenderEvent::Speaker { key, event });
            backend.poll();
        }
        let now = backend.on_demand_now(Instant::now());
        backend.on_demand.window(0.1, now);
        reported(&mut backend, &fake, &left, TakeoverReport::NoEvidence);

        let calls = fake.take_calls();
        let retried = calls.contains(&Call::RetryClosed(speaker_id(&left.key)));
        let let_go = calls.contains(&Call::RemoveTarget(pair));
        assert_eq!(
            (retried, let_go),
            (right_event.is_none(), right_event.is_some()),
            "Right: {right_event:?}, {calls:?}"
        );
    }
}

// Another sender took one member: to the user the pair is one speaker, so it
// is let go whole and waits for sound.
// covers: P181, S482
#[test]
fn a_pair_with_one_member_taken_yields_as_a_whole() {
    let (mut backend, fake, pair, [left, _]) = playing_pair();
    reported(
        &mut backend,
        &fake,
        &left,
        TakeoverReport::Taken { group: None },
    );
    let calls = fake.take_calls();
    assert!(
        calls.contains(&Call::RemoveTarget(pair.clone())),
        "{calls:?}"
    );
    assert!(matches!(
        backend.on_demand.status(&pair),
        Some(Status::Waiting { .. })
    ));
}

// The pair and the home theater group of the same speakers are both on: when
// another sender takes one member both are let go, or the one left on would
// play on one side.
// covers: P181, S482
#[test]
fn a_pair_and_its_group_both_yield_a_taken_member() {
    let (mut backend, fake, pair, [left, _]) = playing_pair();
    let mut group = stereo_pair().0;
    group.id.kind = audiosync_airplay::targets::TargetKind::HomeTheater;
    let theater = group.id.to_string();
    fake.target(&group);
    backend.poll();
    backend.set_airplay_enabled(&theater, true).unwrap();
    backend.poll();
    fake.take_calls();
    reported(
        &mut backend,
        &fake,
        &left,
        TakeoverReport::Taken { group: None },
    );
    let calls = fake.take_calls();
    let removed: Vec<&Call> = calls
        .iter()
        .filter(|call| matches!(call, Call::RemoveTarget(_)))
        .collect();
    let both = [Call::RemoveTarget(pair), Call::RemoveTarget(theater)];
    assert_eq!(removed, both.iter().collect::<Vec<_>>());
}
