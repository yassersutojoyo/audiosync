// S483 after a sleep, on each system's `Instant`: Windows' QueryPerformanceCounter
// counts the sleep, the Mac's CLOCK_UPTIME_RAW and Linux's CLOCK_MONOTONIC do
// not. The desktop host reports a wake it found only by the wall-clock gap (a
// missed suspend notice, S332) with `set_asleep(false, ..)` alone, so on
// Windows the whole sleep reads as idle and the first window releases.

use audiosync_core::policy::Seconds;
use audiosync_core::policy::on_demand::{Action, OnDemand, WINDOW};

const RELEASE_MINUTES: u32 = 15;
const SLEEP: Seconds = 8.0 * 3600.0;

/// One minute of quiet before the sleep, the sleep, then the first quiet
/// window after the wake. `clock_counts_sleep`: the policy's clock moves over
/// the sleep. `suspend_notice`: the host saw the suspend notice.
fn released_at_wake(clock_counts_sleep: bool, suspend_notice: bool) -> bool {
    let mut now: Seconds = 0.0;
    let mut policy = OnDemand::new(now);
    policy.switched_on("tv");
    assert!(policy.set_release(Some(RELEASE_MINUTES), now).is_empty());
    for _ in 0..600 {
        now += WINDOW;
        assert!(policy.window(0.0, now).is_empty());
    }
    if suspend_notice {
        policy.set_asleep(true, now);
    }
    if clock_counts_sleep {
        now += SLEEP;
    }
    now += 1.0;
    policy.set_asleep(false, now);
    now += WINDOW;
    policy.window(0.0, now).contains(&Action::Release("tv"))
}

#[test]
fn a_clock_that_stops_over_the_sleep_never_releases_at_the_wake() {
    assert!(!released_at_wake(false, true), "Mac, with the sleep notice");
    assert!(
        !released_at_wake(false, false),
        "Linux, wake found by the gap"
    );
}

#[test]
fn a_noticed_sleep_on_a_clock_that_counts_it_is_no_idle_time() {
    assert!(
        !released_at_wake(true, true),
        "Windows, suspend notice seen"
    );
}

#[test]
fn a_wake_found_by_the_gap_on_a_clock_that_counts_the_sleep_is_no_idle_time() {
    assert!(
        !released_at_wake(true, false),
        "Windows, suspend notice missed: the sleep counted as idle and released at the wake"
    );
}

/// A dark wake (Mac Power Nap) inside a sleep the host was told of: the
/// clock moves and the host may feed windows, but the user still sleeps the
/// machine. `dark_wake_minutes` of quiet windows are fed while asleep.
fn released_in_dark_wake(dark_wake_minutes: u32) -> bool {
    let mut now: Seconds = 0.0;
    let mut policy = OnDemand::new(now);
    policy.switched_on("tv");
    assert!(policy.set_release(Some(RELEASE_MINUTES), now).is_empty());
    for _ in 0..(10 * 600) {
        now += WINDOW;
        assert!(policy.window(0.0, now).is_empty());
    }
    policy.set_asleep(true, now);
    let mut released = false;
    for _ in 0..(dark_wake_minutes * 600) {
        now += WINDOW;
        released |= policy.window(0.0, now).contains(&Action::Release("tv"));
    }
    released
}

#[test]
fn a_short_dark_wake_releases_nothing() {
    assert!(!released_in_dark_wake(1), "control: 11 idle minutes in all");
}

#[test]
fn a_dark_wake_inside_a_sleep_is_no_idle_time() {
    assert!(
        !released_in_dark_wake(6),
        "10 idle minutes then a 6 minute dark wake: released while asleep"
    );
}

/// What the end of an evidence window does to a speaker the receiver closed
/// `close_after` seconds after a wake, the music paused; `noticed`: the host
/// saw the sleep notice.
fn after_a_close_past_the_wake(
    noticed: bool,
    close_after: Seconds,
) -> Option<Action<&'static str>> {
    let mut now: Seconds = 0.0;
    let mut policy = OnDemand::new(now);
    policy.switched_on("tv");
    if noticed {
        policy.set_asleep(true, now);
    }
    now += 1.0;
    policy.set_asleep(false, now);
    now += close_after;
    policy.closed_by_receiver(&"tv", &"tv");
    policy.no_evidence(&"tv", &"tv", false, now + 10.0)
}

// A receiver that gave up on the sleeping host closes at the first exchange
// after the wake, however long the network took to come back.
// covers: S482
#[test]
fn a_close_before_any_answer_after_a_noticed_wake_is_retried() {
    assert_eq!(
        after_a_close_past_the_wake(true, 1.0),
        Some(Action::Start("tv"))
    );
    assert_eq!(
        after_a_close_past_the_wake(true, 120.0),
        Some(Action::Start("tv"))
    );
}

// A wake found only by the clock holds nothing: the close is judged as usual.
// covers: S482
#[test]
fn a_wake_found_only_by_the_clock_holds_nothing() {
    assert_eq!(
        after_a_close_past_the_wake(false, 1.0),
        Some(Action::Release("tv"))
    );
}

// Once the receiver answered after the wake, its close is judged as usual.
// covers: S482
#[test]
fn a_close_after_the_receiver_answered_past_the_wake_is_judged_as_usual() {
    let mut policy = OnDemand::new(0.0);
    policy.switched_on("tv");
    policy.set_asleep(true, 0.0);
    policy.set_asleep(false, 1.0);
    policy.answered(&"tv", &"tv");
    policy.closed_by_receiver(&"tv", &"tv");
    assert_eq!(
        policy.no_evidence(&"tv", &"tv", false, 12.0),
        Some(Action::Release("tv"))
    );
}

// A pair reports one close per member (P177): the second must not undo the
// sleep's loss the first one found.
// covers: S482
#[test]
fn a_pair_whose_members_both_close_after_a_noticed_wake_is_retried() {
    let mut policy = OnDemand::new(0.0);
    policy.switched_on("pair");
    policy.set_asleep(true, 0.0);
    policy.set_asleep(false, 1.0);
    policy.closed_by_receiver(&"pair", &"left");
    policy.closed_by_receiver(&"pair", &"right");
    assert_eq!(
        policy.no_evidence(&"pair", &"left", false, 12.0),
        Some(Action::Retry("left"))
    );
    assert_eq!(
        policy.no_evidence(&"pair", &"right", false, 12.0),
        Some(Action::Retry("right"))
    );
}
