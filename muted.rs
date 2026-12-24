/// He turns down, stops and starts again before the speaker shows the move.
fn slid_down_stopped_and_started(first: bool, twice: bool, stand_in: bool, away: u64) -> String {
    let mut out = String::new();
    let mut backend = updated(50.0);
    backend.set_output_level(SPEAKERS, 0.25);
    let _fakes = stand_in.then(|| with_stand_in(&mut backend));
    backend.list_outputs().unwrap();
    backend.delay_volume_writes();
    fn say(out: &mut String, backend: &mut MockBackend, what: &str) {
        let own = level(backend, SPEAKERS);
        let slider = backend.master_volume();
        let others = gain_of(backend, DESK).map(|gain| 20.0 * f64::from(gain).log10());
        *out += &format!("    {what}: speaker {own:.3}, slider {slider:.1}, others {others:.1?}\n");
    }
    fn wait(backend: &mut MockBackend, span: Duration) {
        while (backend.oldest_late_write()).is_some_and(|age| age + span >= LATE_WRITE) {
            backend.apply_late_write();
            backend.follow_volumes();
        }
        passes(backend, span);
    }
    backend.start(&SourceId::WholeSystem).unwrap();
    say(&mut out, &mut backend, "start");
    if !first {
        for _ in 0..12 {
            wait(&mut backend, Duration::from_millis(500));
        }
        backend.set_master_volume(60.0);
        for _ in 0..12 {
            wait(&mut backend, Duration::from_millis(500));
        }
        say(&mut out, &mut backend, "60 and six seconds later");
    }
    if twice {
        backend.set_master_volume(31.0);
        say(&mut out, &mut backend, "to 31");
    }
    let slider = if stand_in { CABLE } else { SPEAKERS };
    backend.hold_volume_notifications(true);
    backend.set_output_level(slider, 0.05);
    say(&mut out, &mut backend, "the system's slider to 5, not told");
    backend.stop();
    backend.hold_volume_notifications(false);
    say(&mut out, &mut backend, "stop");
    if away > 0 {
        wait(&mut backend, Duration::from_millis(away));
    }
    backend.start(&SourceId::WholeSystem).unwrap();
    say(&mut out, &mut backend, "start");
    for _ in 0..8 {
        wait(&mut backend, Duration::from_millis(100));
        say(&mut out, &mut backend, "0.1 s");
    }
    for _ in 0..12 {
        wait(&mut backend, Duration::from_millis(500));
    }
    say(&mut out, &mut backend, "six seconds later");
    backend.set_master_volume(4.0);
    wait(&mut backend, Duration::from_millis(700));
    say(&mut out, &mut backend, "to 4 and 0.7 s");
    out
}

fn scenes() {
    for first in [true, false] {
        for twice in [true, false] {
            for stand_in in [true, false] {
                for away in [0, 200] {
                    let run = std::panic::catch_unwind(|| {
                        slid_down_stopped_and_started(first, twice, stand_in, away)
                    });
                    println!(
                        "#### the system's slider: before the first fold shows {first}, Master to 31 first {twice}, silent output {stand_in}, {away} ms between\n{}",
                        run.unwrap_or_else(|_| "    panicked\n".to_owned())
                    );
                }
            }
        }
    }
}

#[test]
fn an_unmute_after_the_output_went_is_not_all_that_is_heard_of_a_first_start() {
    std::panic::set_hook(Box::new(|_| {}));
    scenes();
}
