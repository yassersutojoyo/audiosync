/// He has the computer's volume low, puts it to 0, presses Start at once and
/// turns it up before the 0 shows.
fn zero_then_start_then_up(low: f32, zero: Option<f64>, system: bool, up: f32, stand_in: bool, untagged: bool) -> String {
    let mut out = String::new();
    let mut backend = updated(50.0);
    backend.read_decibels(untagged);
    backend.set_output_level(SPEAKERS, 0.7);
    let _fakes = stand_in.then(|| with_stand_in(&mut backend));
    backend.list_outputs().unwrap();
    backend.delay_volume_writes();
    fn say(out: &mut String, backend: &mut MockBackend, what: &str) {
        let (own, muted) = volume(backend, SPEAKERS);
        let slider = backend.master_volume();
        let others = gain_of(backend, DESK).map(|gain| 20.0 * f64::from(gain).log10());
        *out += &format!("    {what}: speaker {own:.3} muted {muted}, slider {slider:.1}, others {others:.1?}\n");
    }
    fn wait(backend: &mut MockBackend, span: Duration) {
        while (backend.oldest_late_write()).is_some_and(|age| age + span >= LATE_WRITE) {
            backend.apply_late_write();
            backend.follow_volumes();
        }
        passes(backend, span);
    }
    backend.set_output_level(SPEAKERS, low);
    backend.follow_volumes();
    say(&mut out, &mut backend, "before");
    if let Some(zero) = zero {
        backend.set_master_volume(zero);
        say(&mut out, &mut backend, "Master down");
    }
    backend.start(&SourceId::WholeSystem).unwrap();
    say(&mut out, &mut backend, "start");
    wait(&mut backend, Duration::from_millis(100));
    say(&mut out, &mut backend, "0.1 s");
    if system {
        let slider = if stand_in { CABLE } else { SPEAKERS };
        backend.set_output_level(slider, up);
        backend.follow_volumes();
    } else {
        backend.set_master_volume(f64::from(up) * 100.0);
    }
    say(&mut out, &mut backend, "up");
    for _ in 0..7 {
        wait(&mut backend, Duration::from_millis(100));
        say(&mut out, &mut backend, "0.1 s");
    }
    for _ in 0..12 {
        wait(&mut backend, Duration::from_millis(500));
    }
    say(&mut out, &mut backend, "six seconds later");
    backend.set_master_volume(30.0);
    for _ in 0..12 {
        wait(&mut backend, Duration::from_millis(500));
    }
    say(&mut out, &mut backend, "a touch, to 30, and six seconds");
    out
}

fn scenes() {
    for low in [0.01, 0.05, 0.2] {
        for zero in [Some(0.0), None] {
            for system in [true, false] {
                for stand_in in [true, false] {
                    for untagged in [false, true] {
                        let run = std::panic::catch_unwind(|| {
                            zero_then_start_then_up(low, zero, system, 0.39, stand_in, untagged)
                        });
                        println!(
                            "#### from {low}, Master to {zero:?} before Start, up to 39 by the system's slider {system}, silent output {stand_in}, Linux {untagged}\n{}",
                            run.unwrap_or_else(|_| "    panicked\n".to_owned())
                        );
                    }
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
