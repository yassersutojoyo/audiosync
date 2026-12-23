    #[test]
    fn proof_a_mute_a_stop_an_unmute_and_a_start() {
        let (speakers, cable) = (switch_fakes::SPEAKERS, switch_fakes::CABLE);
        for stand_in in [true, false] {
            for gap in [0, 300, 1000, 3000] {
                let mut backend = MockBackend::empty();
                backend.connect_output(speakers, "Speakers");
                backend.connect_output(HEADPHONES, "Headphones");
                backend.connect_output(cable, "Cable");
                backend.set_default_output(speakers);
                backend.set_output_level(speakers, 0.47);
                backend.set_output_enabled(speakers, true).unwrap();
                backend.set_output_enabled(HEADPHONES, true).unwrap();
                backend.list_outputs().unwrap();
                if stand_in {
                    drop(with_switch(&mut backend));
                }
                let shown = if stand_in { cable } else { speakers };
                let tell = |backend: &mut MockBackend, step: &str| {
                    for _ in 0..gap / 100 {
                        backend.poll();
                        backend.hold_ui_loop(Duration::from_millis(100));
                    }
                    backend.poll();
                    let gain = |id: &str| {
                        let session = backend.session.as_ref()?;
                        Some(session.outputs.get(id)?.gain.get())
                    };
                    let gains = (gain(HEADPHONES), gain(speakers));
                    let mut muted = |id: &str| Some(backend.driver_mut().endpoint_volume(id).ok()?.muted);
                    let muted = (muted(speakers), muted(cable));
                    println!(
                        "MUTE094 stand-in {stand_in} gap {gap} {step}: others {:?}, speakers {:?} \
                         muted {:?}, stand-in muted {:?}, Master {:.0}",
                        gains.0,
                        gains.1,
                        muted.0,
                        muted.1,
                        backend.master_volume()
                    );
                };
                backend.start(&SourceId::WholeSystem).unwrap();
                tell(&mut backend, "start");
                backend.mute_output(shown, true);
                tell(&mut backend, "mute in the system");
                backend.stop();
                tell(&mut backend, "stop");
                backend.mute_output(speakers, false);
                tell(&mut backend, "unmute in the system");
                backend.start(&SourceId::WholeSystem).unwrap();
                tell(&mut backend, "start again");
            }
        }
    }
}
