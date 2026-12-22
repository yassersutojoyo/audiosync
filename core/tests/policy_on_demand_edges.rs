//! Edges of the speakers-on-demand policy (S481 to S483) found by the fault
//! hunt: a second release, music starting as the idle time ends, a close
//! while Quiet with the user's music right after it, and the idle release
//! against a taken speaker.

use audiosync_core::policy::on_demand::{Action, OnDemand, Status, WINDOW};

fn at(n: u32) -> f64 {
    f64::from(n) * WINDOW
}

// After one release, a speaker switched on again (or a new one) while nothing
// plays is released by a later idle time too, not held until lasting sound.
// covers: S483
#[test]
fn a_speaker_switched_on_after_a_release_is_released_again_when_nothing_plays() {
    let mut policy = OnDemand::new(0.0);
    policy.switched_on("kitchen".to_owned());
    assert!(policy.set_release(Some(1), 0.0).is_empty());
    let mut actions = Vec::new();
    for n in 1..=700u32 {
        actions.extend(policy.window(0.0, at(n)));
    }
    assert_eq!(actions, vec![Action::Release("kitchen".to_owned())]);
    policy.switched_on("bedroom".to_owned());
    let mut later = Vec::new();
    for n in 701..=2500u32 {
        later.extend(policy.window(0.0, at(n)));
    }
    assert_eq!(
        policy.status(&"bedroom".to_owned()),
        Some(Status::Released),
        "the speaker switched on after the release is held with nothing playing"
    );
    assert_eq!(later, vec![Action::Release("bedroom".to_owned())]);
}

// Music that starts 2 s before the idle time runs out and goes on to be
// lasting sound releases nothing.
// covers: S483
#[test]
fn music_starting_just_before_the_idle_time_ends_releases_nothing() {
    let mut policy = OnDemand::new(0.0);
    policy.switched_on("kitchen".to_owned());
    assert!(policy.set_release(Some(1), 0.0).is_empty());
    let mut actions = Vec::new();
    for n in 1..=880u32 {
        let peak = if n > 580 { 0.1 } else { 0.0 };
        actions.extend(policy.window(peak, at(n)));
    }
    assert!(policy.playing());
    assert!(
        actions.is_empty(),
        "the song released and restarted the speaker: {actions:?}"
    );
}

// Closed while Quiet with no evidence, Waiting counts from the close: the
// user's music starting 3 s after the close, inside P249's window, brings the
// speaker back, and not before the window ends.
// covers: S482
#[test]
fn music_started_after_a_quiet_close_brings_the_speaker_back() {
    let key = "kitchen".to_owned();
    let mut policy = OnDemand::new(0.0);
    policy.switched_on(key.clone());
    let mut actions = Vec::new();
    for n in 1..=1400u32 {
        if n == 200 {
            policy.closed_by_receiver(&key, &key);
        }
        if n == 300 {
            assert!(
                actions.is_empty(),
                "a start before the window ended: {actions:?}"
            );
            assert_eq!(
                policy.no_evidence(&key, &key, false, at(n)),
                Some(Action::Release(key.clone()))
            );
        }
        let peak = if n > 230 { 0.1 } else { 0.0 };
        actions.extend(policy.window(peak, at(n)));
    }
    assert!(policy.playing());
    assert_eq!(
        policy.status(&key),
        Some(Status::Active),
        "the speaker stays out while the user's music plays; actions {actions:?}"
    );
    assert_eq!(actions, vec![Action::Start(key)]);
}

// Taken is unchanged: Waiting counts from the report, so music that began
// before it never brings the speaker back.
// covers: S482
#[test]
fn music_running_through_a_take_leaves_the_speaker_waiting() {
    let key = "kitchen".to_owned();
    let mut policy = OnDemand::new(0.0);
    policy.switched_on(key.clone());
    let mut actions = Vec::new();
    for n in 1..=1400u32 {
        if n == 250 {
            policy.taken(&key, at(n));
        }
        let peak = if n > 230 { 0.1 } else { 0.0 };
        actions.extend(policy.window(peak, at(n)));
    }
    assert_eq!(
        policy.status(&key),
        Some(Status::Waiting { since: at(250) })
    );
    assert!(actions.is_empty(), "{actions:?}");
}

// A speaker another sender took stays Waiting through the idle release, so
// turning the release off does not take it back.
// covers: S482, S483
#[test]
fn turning_the_release_off_leaves_a_taken_speaker_with_the_other_sender() {
    let key = "ap:living".to_owned();
    let mut policy = OnDemand::new(0.0);
    policy.switched_on(key.clone());
    assert!(policy.set_release(Some(1), 0.0).is_empty());
    let mut released = Vec::new();
    for n in 1..=615u32 {
        if n == 100 {
            policy.taken(&key, at(n));
        }
        released.extend(policy.window(0.0, at(n)));
    }
    assert!(released.is_empty(), "{released:?}");
    let actions = policy.set_release(None, 61.5);
    assert!(
        !actions.contains(&Action::Start(key.clone())),
        "switching the release off restarted a speaker another sender holds: {actions:?}"
    );
    assert_eq!(
        policy.status(&key),
        Some(Status::Waiting { since: at(100) })
    );
}
