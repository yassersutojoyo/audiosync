
/// When the volume of a muted computer is turned down.
#[derive(Clone, Copy, Debug, PartialEq)]
enum TurnedDown {
    Playing,
    BeforeAStop,
    AfterAStop,
}

/// What the default output is for a while after the stop.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Visit {
    Nothing,
    Output,
    Jack,
    /// The other jack is at 0, and he raises it there before the first is back.
    JackAtZero,
    /// The session starts on the other output.
    StaysThere,
}

fn others_play(backend: &MockBackend) -> f64 {
    let gain = gain_of(backend, DESK).map_or(f64::NAN, f64::from);
    20.0 * gain.log10() - row_db(60.0, 0.0)
}

fn default_goes_to(
    backend: &mut MockBackend,
    switch: Option<&(Shared<Fake>, Shared<Store>)>,
    id: &str,
) {
    backend.set_default_output(id);
    if let Some((fake, _)) = switch {
        let mut fake = fake.0.borrow_mut();
        fake.console = Some(id.to_owned());
        fake.multimedia = Some(id.to_owned());
    }
    follow_default(backend);
    all_show(backend);
}

/// The others' dB at 88 %, by the law at 14 %, after the unmute where the
/// speakers stay, and after it where they went, with the slider there.
fn muted_and_turned_down(
    (untagged, stand_in): (bool, bool),
    down: TurnedDown,
    visit: Visit,
    goes: bool,
) -> (f64, f64, f64) {
    let mut backend = backend(untagged);
    backend.connect_output(HEADSET, "Headset");
    backend.set_output_level(HEADSET, 0.2);
    backend.list_outputs().unwrap();
    let switch = stand_in.then(|| with_stand_in(&mut backend));
    let shown = if stand_in { CABLE } else { SPEAKERS };
    let mut steps = Vec::new();
    let mut note = |what: &str, backend: &mut MockBackend| {
        let cable = volume(backend, CABLE);
        steps.push(format!(
            "    {what}: Master {:.0} {:?}, silent output {cable:?}, others {:.1}",
            backend.master_volume(),
            backend.master_view().silence,
            others_play(backend),
        ));
    };
    backend.start(&SourceId::WholeSystem).unwrap();
    all_show(&mut backend);
    backend.set_output_level(shown, 0.88);
    all_show(&mut backend);
    let had = others_play(&backend);
    note("plays at 88", &mut backend);
    let turns_down = |backend: &mut MockBackend, id: &str| {
        backend.mute_output(id, true);
        all_show(backend);
        backend.set_output_level(id, 0.14);
        all_show(backend);
    };
    if down != TurnedDown::AfterAStop {
        turns_down(&mut backend, shown);
        note("muted, then 14", &mut backend);
    }
    if down != TurnedDown::Playing {
        backend.stop();
        all_show(&mut backend);
        if down == TurnedDown::AfterAStop {
            turns_down(&mut backend, SPEAKERS);
        }
        note("stopped, muted at 14", &mut backend);
        match visit {
            Visit::Nothing => {}
            Visit::Output => {
                default_goes_to(&mut backend, switch.as_ref(), HEADSET);
                default_goes_to(&mut backend, switch.as_ref(), SPEAKERS);
            }
            Visit::StaysThere => default_goes_to(&mut backend, switch.as_ref(), HEADSET),
            Visit::JackAtZero => {
                plug(&mut backend, JACKS[1]);
                backend.set_output_level(SPEAKERS, 0.0);
                backend.mute_output(SPEAKERS, false);
                all_show(&mut backend);
                backend.set_output_level(SPEAKERS, 0.27);
                backend.follow_volumes();
                plug(&mut backend, JACKS[0]);
                backend.set_output_level(SPEAKERS, 0.14);
                backend.mute_output(SPEAKERS, true);
                all_show(&mut backend);
            }
            Visit::Jack => {
                for (jack, level, muted) in [(JACKS[1], 0.27, false), (JACKS[0], 0.14, true)] {
                    plug(&mut backend, jack);
                    backend.set_output_level(SPEAKERS, level);
                    backend.mute_output(SPEAKERS, muted);
                    all_show(&mut backend);
                }
            }
        }
        note("the visit", &mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        all_show(&mut backend);
        note("started", &mut backend);
    }
    let mut now = shown;
    if visit == Visit::StaysThere {
        now = if stand_in { CABLE } else { HEADSET };
    } else if goes {
        backend.disconnect_output(SPEAKERS);
        if stand_in {
            follow_default(&mut backend);
            all_show(&mut backend);
        } else {
            default_goes_to(&mut backend, None, HEADSET);
            now = HEADSET;
        }
        note("the speakers unplugged", &mut backend);
    }
    backend.mute_output(now, false);
    backend.mute_master(false);
    all_show(&mut backend);
    note("unmuted", &mut backend);
    let unmuted = others_play(&backend);
    let slider = level(&mut backend, now);
    backend.set_output_level(now, (slider - 0.02) as f32);
    all_show(&mut backend);
    note("2 % down", &mut backend);
    println!(
        "NUMBERS untagged {untagged}, silent output {stand_in}, turned down {down:?}, visit \
         {visit:?}, unplugged {goes}: had {had:.1}, 14 % is {:.1}, unmuted {unmuted:.1}, slider {slider:.2}",
        had + position_db(14.0) - position_db(88.0)
    );
    for step in steps {
        println!("{step}");
    }
    (had, unmuted, slider)
}

#[test]
fn an_unmute_after_the_output_went_plays_the_others_at_the_level_chosen_last() {
    use TurnedDown::{AfterAStop, BeforeAStop, Playing};
    let mut louder = Vec::new();
    for host in [(false, true), (false, false), (true, true), (true, false)] {
        for (down, visit) in [
            (Playing, Visit::Nothing),
            (BeforeAStop, Visit::Nothing),
            (BeforeAStop, Visit::Output),
            (BeforeAStop, Visit::Jack),
            (AfterAStop, Visit::Nothing),
            (AfterAStop, Visit::Output),
            (AfterAStop, Visit::Jack),
            (BeforeAStop, Visit::JackAtZero),
            (AfterAStop, Visit::JackAtZero),
            (BeforeAStop, Visit::StaysThere),
            (AfterAStop, Visit::StaysThere),
        ] {
            for goes in [false, true] {
                let (had, unmuted, _) = muted_and_turned_down(host, down, visit, goes);
                let chosen = had + position_db(14.0) - position_db(88.0);
                if unmuted > chosen + 0.8 {
                    louder.push(format!(
                        "{host:?} {down:?} {visit:?} goes {goes}: {unmuted:.1}, chosen {chosen:.1}"
                    ));
                }
            }
        }
    }
    println!("LOUDER {louder:#?}");
}

#[test]
fn an_unmute_after_the_output_went_row_by_row() {
    for (untagged, stand_in) in [(false, true), (false, false), (true, true), (true, false)] {
        let mut backend = backend(untagged);
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.5);
        backend.list_outputs().unwrap();
        let _switch = stand_in.then(|| with_stand_in(&mut backend));
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        let heard = gain_db(&backend, DESK);
        backend.stop();
        backend.mute_output(SPEAKERS, true);
        backend.set_output_level(SPEAKERS, 0.2);
        backend.follow_volumes();
        for id in [HEADSET, SPEAKERS] {
            backend.set_default_output(id);
            follow_default(&mut backend);
        }
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.disconnect_output(SPEAKERS);
        if !stand_in {
            backend.set_default_output(HEADSET);
        }
        follow_default(&mut backend);
        assert_eq!(gain_of(&backend, DESK), Some(0.0));
        let mut chosen = heard + position_db(20.0) - position_db(70.0);
        if stand_in {
            backend.mute_output(CABLE, false);
        } else {
            backend.set_output_level(HEADSET, 0.4);
            chosen += position_db(40.0) - position_db(50.0);
        }
        backend.follow_volumes();
        let plays = gain_db(&backend, DESK);
        println!(
            "ROW untagged {untagged}, silent output {stand_in}: plays {plays:.2}, chosen {chosen:.2}"
        );
    }
}

/// The suite's own first 1000 random orders, with the account as it was and
/// as it is, and every step of a red one.
#[test]
fn an_unmute_after_the_output_went_in_the_first_orders() {
    for old in [true, false] {
        OLD_ACCOUNT.store(old, std::sync::atomic::Ordering::Relaxed);
        let red = std::sync::Mutex::new(Vec::new());
        let seeds = |first: u64| {
            for seed in (first..1000).step_by(4) {
                let mut walk = Walk::new(seed);
                let steps = std::panic::AssertUnwindSafe(|| {
                    for _ in 0..40 {
                        walk.step();
                    }
                    walk.ends();
                });
                if let Err(panic) = std::panic::catch_unwind(steps) {
                    let words = panic.downcast_ref::<&str>().map(|why| (*why).to_owned());
                    let why = panic.downcast_ref::<String>().cloned().or(words);
                    red.lock().unwrap().push((seed, why, walk.steps));
                }
            }
        };
        std::thread::scope(|scope| {
            for first in 0..4 {
                let seeds = &seeds;
                scope.spawn(move || seeds(first));
            }
        });
        let red = red.into_inner().unwrap();
        println!("ORDERS 0 to 999, old account {old}: {} red", red.len());
        for (seed, why, steps) in &red {
            println!("ORDER {seed}, old account {old}: {why:?}");
            for (number, step) in steps.iter().enumerate() {
                println!("ORDER {seed} step {number}: {step}");
            }
        }
    }
}
