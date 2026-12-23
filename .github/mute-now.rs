/// A mute, Stop, an unmute in the system and Start, `gaps` ms apart.
#[derive(Clone, Copy, Debug)]
struct MuteOrder {
    untagged: bool,
    stand_in: bool,
    way: &'static str,
    lag: u64,
    gaps: [u64; 3],
}

fn goes_by(backend: &mut MockBackend, span: u64, lag: u64) {
    let ms = Duration::from_millis;
    for at in (0..span).step_by(50) {
        while backend
            .oldest_late_write()
            .is_some_and(|age| age >= ms(lag))
        {
            backend.apply_late_write();
            backend.follow_volumes();
        }
        if at % 500 == 0 {
            backend.default_checked = None;
            backend.system_master.check_soon();
        }
        backend.follow_volumes();
        backend.poll();
        backend.hold_ui_loop(ms(50));
    }
}

fn plays(backend: &MockBackend) -> bool {
    gain_of(backend, DESK).is_some_and(|gain| gain > 0.0)
}

fn seen(backend: &mut MockBackend) -> String {
    let (speakers, stand_in) = (volume(backend, SPEAKERS), volume(backend, CABLE));
    let others = gain_of(backend, DESK).map(|gain| 20.0 * gain.log10());
    format!(
        "others {others:.1?}, speakers {:.2} muted {}, stand-in {:.2} muted {}, screen {:.0} {:?}",
        speakers.0,
        speakers.1,
        stand_in.0,
        stand_in.1,
        backend.master_volume(),
        backend.master_view().silence
    )
}

/// Plays `order`, printing each step with `told`.
fn muted_over_a_stop(order: MuteOrder, told: bool) -> MockBackend {
    let mut backend = backend(order.untagged);
    if order.stand_in {
        drop(with_stand_in(&mut backend));
    }
    let shown = if order.stand_in { CABLE } else { SPEAKERS };
    backend.start(&SourceId::WholeSystem).unwrap();
    backend.poll();
    backend.set_master_volume(47.0);
    backend.follow_volumes();
    goes_by(&mut backend, 3000, 0);
    if order.lag > 0 {
        backend.delay_volume_writes();
    }
    let tell = |backend: &mut MockBackend, step: &str| {
        backend.follow_volumes();
        if told {
            println!("MUTE   {step}: {}", seen(backend));
        }
    };
    tell(&mut backend, "before");
    if order.way != "app" {
        backend.mute_output(shown, true);
        tell(&mut backend, "mute in the system");
    }
    if order.way != "system" {
        backend.mute_master(true);
        tell(&mut backend, "mute in the app");
    }
    goes_by(&mut backend, order.gaps[0], order.lag);
    backend.stop();
    tell(&mut backend, "stop");
    goes_by(&mut backend, order.gaps[1], order.lag);
    backend.mute_output(SPEAKERS, false);
    tell(&mut backend, "unmute in the system");
    goes_by(&mut backend, order.gaps[2], order.lag);
    tell(&mut backend, "right before start");
    backend.start(&SourceId::WholeSystem).unwrap();
    tell(&mut backend, "start");
    backend
}

#[test]
fn proof_a_mute_a_stop_an_unmute_and_a_start() {
    let spans = [0, 150, 300, 700, 2000];
    for untagged in [false, true] {
        for stand_in in [true, false] {
            for way in ["both"] {
                for lag in [0, 300] {
                    let (mut silent, mut tried, mut slowest) = (Vec::new(), 0, 0);
                    for mute in spans {
                        for stop in spans {
                            for unmute in spans {
                                let order = MuteOrder {
                                    untagged,
                                    stand_in,
                                    way,
                                    lag,
                                    gaps: [mute, stop, unmute],
                                };
                                let mut backend = muted_over_a_stop(order, false);
                                tried += 1;
                                let mut waited = 0;
                                while !plays(&backend) && waited < 5000 {
                                    goes_by(&mut backend, 50, lag);
                                    waited += 50;
                                }
                                goes_by(&mut backend, 3000, lag);
                                if plays(&backend) {
                                    slowest = slowest.max(waited);
                                } else {
                                    silent.push(order);
                                }
                            }
                        }
                    }
                    let took = |order: &MuteOrder| order.gaps.iter().sum::<u64>();
                    let longest = silent.iter().copied().max_by_key(took);
                    println!(
                        "MUTE {} stand-in {stand_in} by {way} lag {lag}: {} of {tried} stay \
                         silent, longest {:?}; the others play {slowest} ms after start at the \
                         latest",
                        if untagged { "Linux" } else { "Windows" },
                        silent.len(),
                        longest.map(|order| order.gaps)
                    );
                    let mut gaps = silent.iter().map(|order| order.gaps).collect::<Vec<_>>();
                    gaps.sort_by_key(|gaps| gaps.iter().sum::<u64>());
                    println!("MUTE   silent: {gaps:?}");
                    if let Some(order) = longest {
                        brings_back(order);
                    }
                }
            }
        }
    }
}

fn brings_back(order: MuteOrder) {
    let mut backend = muted_over_a_stop(order, true);
    goes_by(&mut backend, 8000, order.lag);
    println!("MUTE   8 s on: {}", seen(&mut backend));
    let shown = if order.stand_in { CABLE } else { SPEAKERS };
    for way in [
        "Master one step up",
        "the system's slider one step up",
        "unmute, mute and unmute in the system",
        "unmute in the app",
        "Stop and Start",
    ] {
        let mut backend = muted_over_a_stop(order, false);
        goes_by(&mut backend, 8000, order.lag);
        match way {
            "Master one step up" => backend.set_master_volume(48.0),
            "the system's slider one step up" => backend.set_output_level(shown, 0.49),
            "unmute, mute and unmute in the system" => {
                for muted in [false, true, false] {
                    backend.mute_output(shown, muted);
                    goes_by(&mut backend, 1000, order.lag);
                    let step = if muted { "mute" } else { "unmute" };
                    println!("MUTE     {step} in the system: {}", seen(&mut backend));
                }
            }
            "unmute in the app" => backend.mute_master(false),
            _ => {
                backend.stop();
                goes_by(&mut backend, 2000, order.lag);
                backend.start(&SourceId::WholeSystem).unwrap();
            }
        }
        goes_by(&mut backend, 3000, order.lag);
        println!("MUTE   after {way}: {}", seen(&mut backend));
    }
}
