/// Every 20 ms for `span` ms, a write showing after `lag` ms: what the
/// speakers, the headset and the desk play.
fn sounds(backend: &mut MockBackend, span: u64, lag: u64) -> Vec<[f64; 3]> {
    let lag = Duration::from_millis(lag);
    (0..span / 20)
        .map(|_| {
            passes(backend, Duration::from_millis(20));
            while backend.oldest_late_write().is_some_and(|age| age >= lag) {
                backend.apply_late_write();
                backend.follow_volumes();
            }
            [SPEAKERS, HEADSET, DESK].map(|id| audible(heard_db(backend, id)))
        })
        .collect()
}

/// The runs of one reading: from which ms on, and what plays.
fn runs(heard: &[[f64; 3]]) -> String {
    let mut out = String::new();
    let mut last = None;
    for (step, now) in heard.iter().enumerate() {
        let now = now.map(|db| {
            if db.is_finite() {
                format!("{db:.1}")
            } else {
                "-".to_owned()
            }
        });
        if last.as_ref() != Some(&now) {
            out += &format!(" {}:{}", (step + 1) * 20, now.join("/"));
            last = Some(now);
        }
    }
    out
}

const LAGS: [u64; 4] = [20, 100, 250, 480];

/// A muted master, and a desk that plays while it is.
#[test]
fn the_times_of_a_mute_right_after_a_raise() {
    let mut red = 0;
    let mut all = 0;
    for (source, untagged) in ways() {
        for lag in LAGS {
            for from in [0.0, 39.0, 76.0] {
                for before in [None, Some(0), Some(200)] {
                    for gap in [0, 100, 200, 400, 600, 1000] {
                        let (mut backend, _) = both_on(&source, untagged);
                        backend.set_master_volume(from);
                        all_show(&mut backend);
                        if before.is_some() {
                            backend.stop();
                            lets_time_pass(&mut backend);
                        }
                        backend.delay_volume_writes();
                        backend.set_master_volume(76.0);
                        if let Some(before) = before {
                            sounds(&mut backend, before, lag);
                            backend.start(&source).unwrap();
                        }
                        let first = sounds(&mut backend, gap, lag);
                        backend.mute_master(true);
                        let heard = sounds(&mut backend, 2000, lag);
                        let muted = heard.iter().position(|now| now[0].is_infinite());
                        let shown = &heard[muted.unwrap_or(0)..];
                        let wrong = shown.iter().filter(|now| now[2].is_finite()).count();
                        let first_silent = heard.iter().position(|now| now[2].is_infinite());
                        let again = heard[first_silent.unwrap_or(0)..]
                            .iter()
                            .filter(|now| now[2].is_finite())
                            .count();
                        all += 1;
                        if wrong > 0 || again > 0 || muted.is_none() {
                            red += 1;
                            eprintln!(
                                "TIMES 655 {source:?} untagged {untagged} lag {lag} from {from} \
                                 start after {before:?} mute after {gap}: desk while muted {} ms, \
                                 again {} ms, before{} | after{}",
                                wrong * 20,
                                again * 20,
                                runs(&first),
                                runs(&heard)
                            );
                        }
                    }
                }
            }
        }
    }
    eprintln!("TIMES 655 red in {red} of {all}");
    panic!("printed");
}

/// The headphones picked and set to 19 at rest, right before a start.
#[test]
fn the_times_of_a_level_set_right_before_a_start() {
    let mut red = 0;
    let mut all = 0;
    let set = position_db(19.0);
    for (source, untagged) in ways() {
        for lag in LAGS {
            for muted in [false, true] {
                for picked in [false, true] {
                    for before in [0, 100, 300, 600] {
                        for after in [None, Some(0), Some(100), Some(300), Some(1000)] {
                            let mut backend = backend(untagged);
                            backend.add_app(4242, "player.exe");
                            let (fake, _) = with_stand_in(&mut backend);
                            backend.connect_output(HEADSET, "Headset");
                            backend.set_output_level(HEADSET, 0.9);
                            backend.list_outputs().unwrap();
                            backend.set_output_enabled(HEADSET, true).unwrap();
                            backend.set_output_volume(HEADSET, 100.0);
                            backend.mute_output(HEADSET, muted);
                            backend.poll();
                            if !picked {
                                make_default(&mut backend, &fake, HEADSET);
                            }
                            backend.delay_volume_writes();
                            if picked {
                                picks_the_default(&mut backend, &fake, HEADSET);
                            }
                            backend.set_master_volume(19.0);
                            sounds(&mut backend, before, lag);
                            backend.start(&source).unwrap();
                            let first = sounds(&mut backend, after.unwrap_or(0), lag);
                            if after.is_some() {
                                picks_the_default(&mut backend, &fake, SPEAKERS);
                            }
                            let heard = sounds(&mut backend, 7000, lag);
                            let over = |now: &&[f64; 3]| now[1] > set + STEP_DB;
                            let loud = first.iter().chain(&heard).filter(over).count();
                            let at = volume(&mut backend, HEADSET);
                            let shown = backend.master_volume();
                            all += 1;
                            if loud > 0 {
                                red += 1;
                                eprintln!(
                                    "TIMES 223 {source:?} untagged {untagged} lag {lag} muted \
                                     {muted} picked {picked} start after {before} speakers after \
                                     {after:?}: over {} ms, headset {at:?}, master {shown:.0}, \
                                     before{} | after{}",
                                    loud * 20,
                                    runs(&first),
                                    runs(&heard)
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    eprintln!("TIMES 223 red in {red} of {all}");
    panic!("printed");
}
