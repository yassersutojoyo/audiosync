// S483 and S465: the idle release counts on `Instant`, which on Windows goes
// on counting while the PC sleeps (QueryPerformanceCounter) and on the Mac and
// Linux stands still. So on Windows a sleep longer than the release time is
// idle time: the first poll after the wake releases every AirPlay and Cast
// speaker, Resume Playback After Sleep then waits 30 s for a speaker that
// never comes and sends no play, and with the player paused no lasting sound
// ever brings the speakers back. It needs the player silent by the last poll
// before the PC froze (it paused at the suspend notice); sound left in the
// ring from that last poll would read as Playing at the wake instead.

use std::time::{Duration, Instant};

use audiosync_airplay::error::ErrorKind;
use audiosync_airplay::sender::SpeakerState;

use super::*;
use crate::audio::airplay::tests::{FakeAirPlay, OPEN_TXT, device, id_of};
use crate::audio::mock::MockBackend;
use crate::audio::now_playing::fake::{FakeReader, shared_labels, track};

const SLEEP: Duration = Duration::from_secs(120);

fn paused_polls(backend: &mut MockBackend, reader: &FakeReader) {
    for _ in 0..2 {
        reader.read(Some(track("Spotify.exe", "Song", false, None)));
        backend.poll();
    }
}

/// Music plays to an AirPlay speaker with a 1 minute idle release, the PC
/// sleeps 2 minutes and wakes with the player paused, and the speaker
/// reconnects. Returns what the player was sent. `clock_counts_sleep` moves
/// the policy's clock over the sleep, as Windows' `Instant` does.
fn transport_sent_after_a_sleep(clock_counts_sleep: bool) -> Vec<Transport> {
    let mut backend = MockBackend::empty();
    backend.connect_output("speakers", "Speakers");
    backend.set_output_enabled("speakers", true).unwrap();
    backend.list_outputs().unwrap();
    let reader = FakeReader::with_icon(b"icon");
    backend.set_track_reader(reader.reader());
    backend.set_receiver_labels(shared_labels());
    backend.set_resume_after_sleep(true);
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    reader.read(Some(track("Spotify.exe", "Song", true, None)));
    backend.poll();
    let fake = FakeAirPlay::new();
    backend.set_airplay(fake.link(), None);
    let kitchen = device(1, "Kitchen", OPEN_TXT);
    fake.appear(&kitchen);
    backend.poll();
    backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
    fake.state(&kitchen, SpeakerState::Playing);
    backend.poll();
    backend.set_release_when_quiet(Some(1));

    // Six seconds of music up to now: the policy is Playing (S481).
    let now = backend.on_demand_now(Instant::now());
    for n in (0..60).rev() {
        let actions = backend.on_demand.window(0.1, now - f64::from(n) * 0.1);
        assert!(actions.is_empty());
    }
    assert!(backend.on_demand.playing());

    backend.notify_power(PowerNotice::Suspend);
    backend.poll();
    backend.pass_wall_time(SLEEP);
    if clock_counts_sleep {
        backend.on_demand_origin = backend.on_demand_origin.checked_sub(SLEEP).unwrap();
        backend.on_demand_fed = backend
            .on_demand_fed
            .map(|fed| fed.checked_sub(SLEEP).unwrap());
    }
    backend.notify_power(PowerNotice::Resume);
    paused_polls(&mut backend, &reader);
    fake.fail(&kitchen, ErrorKind::Unreachable);
    backend.poll();
    fake.state(&kitchen, SpeakerState::Playing);
    paused_polls(&mut backend, &reader);
    reader.take_sent()
}

#[test]
fn a_sleep_longer_than_the_release_time_still_resumes_playback_at_the_wake() {
    assert_eq!(
        transport_sent_after_a_sleep(false),
        [Transport::Play],
        "control: a clock that stands still over the sleep (Mac, Linux)"
    );
    assert_eq!(
        transport_sent_after_a_sleep(true),
        [Transport::Play],
        "a clock that counts the sleep (Windows): the speaker was released at the wake"
    );
}
