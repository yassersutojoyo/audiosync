//! Make-up gain for a capture macOS folded from a multichannel output (S490).

use std::f64::consts::PI;

use audiosync_core::eq::{
    BAND_COUNT, EqProcessor, EqSettings, FoldFacts, MAKEUP_NEWEST_MACOS, equalizer, makeup_gain,
};

const BLOCK: usize = 512;
const RATE: f64 = 48_000.0;

/// A default output whose first output stream has `channels`, a single device
/// or an aggregate; the same for the whole system and for chosen apps.
fn whole_system(channels: u32) -> FoldFacts {
    FoldFacts {
        channels,
        stacked: false,
        os_major: MAKEUP_NEWEST_MACOS,
    }
}

fn sine(start: usize, frames: usize, freq: f64, amplitude: f64) -> Vec<f32> {
    (start..start + frames)
        .flat_map(|i| {
            let x = (amplitude * (2.0 * PI * freq * i as f64 / RATE).sin()) as f32;
            [x, x]
        })
        .collect()
}

/// One second of `amplitude` at `freq` in 512-frame blocks: everything played.
fn run(processor: &mut EqProcessor, freq: f64, amplitude: f64) -> Vec<f32> {
    let total = RATE as usize;
    let mut out = Vec::with_capacity(2 * total);
    for start in (0..total).step_by(BLOCK) {
        let mut block = sine(start, BLOCK.min(total - start), freq, amplitude);
        processor.process(&mut block);
        out.extend_from_slice(&block);
    }
    out
}

fn rms_db(samples: &[f32]) -> f64 {
    let energy: f64 = samples.iter().map(|&x| f64::from(x).powi(2)).sum();
    10.0 * (energy / samples.len() as f64).log10()
}

fn largest_step(interleaved: &[f32]) -> f32 {
    let frames: Vec<&[f32]> = interleaved.chunks_exact(2).collect();
    frames
        .windows(2)
        .flat_map(|pair| [pair[1][0] - pair[0][0], pair[1][1] - pair[0][1]])
        .fold(0.0f32, |step, d| step.max(d.abs()))
}

// covers: S490
#[test]
fn two_channels_or_fewer_leave_the_captured_samples_bit_identical() {
    // Over full scale with the equalizer off, and boosted with it on: both pass
    // exactly as before, the first one bit for bit through the delay.
    let hot: Vec<f32> = sine(0, 8 * BLOCK, 440.0, 1.5);
    for settings in [
        EqSettings::default(),
        EqSettings {
            enabled: true,
            preamp_db: 3.0,
            gains_db: [6.0; BAND_COUNT],
        },
    ] {
        for channels in [1, 2] {
            let (factor, _) = makeup_gain(&whole_system(channels));
            assert_eq!(factor, 1.0, "{channels} channels");
            let (mut before, mut before_p) = equalizer();
            before.set_settings(settings);
            let (mut after, mut after_p) = equalizer();
            after.set_settings(settings);
            after.set_makeup_gain(factor);
            for chunk in hot.chunks(2 * BLOCK) {
                let (mut a, mut b) = (chunk.to_vec(), chunk.to_vec());
                before_p.process(&mut a);
                after_p.process(&mut b);
                assert_eq!(a, b, "{channels} channels, {settings:?}");
            }
        }
    }
}

// covers: S490
#[test]
fn eight_and_sixteen_channels_restore_the_two_channel_level() {
    let stereo = {
        let (_, mut processor) = equalizer();
        rms_db(&run(&mut processor, 1000.0, 0.5)[RATE as usize..])
    };
    for channels in [8, 16] {
        let (factor, _) = makeup_gain(&whole_system(channels));
        assert_eq!(factor, f64::from(channels) / 2.0);
        let (mut control, mut processor) = equalizer();
        control.set_makeup_gain(factor);
        let folded = 0.5 * 2.0 / f64::from(channels);
        let level = rms_db(&run(&mut processor, 1000.0, folded)[RATE as usize..]);
        assert!(
            (level - stereo).abs() <= 0.5,
            "{channels} channels: {level:.2} dB against {stereo:.2} dB"
        );
    }
}

// covers: S490, S26
#[test]
fn hot_surround_content_after_make_up_never_exceeds_full_scale() {
    // A 7.1-like fold already at 0.6 peak; four times that is 2.4.
    let (factor, _) = makeup_gain(&whole_system(8));
    let (mut control, mut processor) = equalizer();
    control.set_makeup_gain(factor);
    let total = RATE as usize;
    let mut peak = 0.0f32;
    for start in (0..total).step_by(BLOCK) {
        let frames = BLOCK.min(total - start);
        let mut block: Vec<f32> = (start..start + frames)
            .flat_map(|i| {
                let t = i as f64 / RATE;
                let l = 0.35 * (2.0 * PI * 60.0 * t).sin() + 0.25 * (2.0 * PI * 1500.0 * t).sin();
                let r = 0.35 * (2.0 * PI * 60.0 * t).sin() - 0.25 * (2.0 * PI * 900.0 * t).cos();
                [l as f32, r as f32]
            })
            .collect();
        processor.process(&mut block);
        peak = block.iter().fold(peak, |p, x| p.max(x.abs()));
    }
    assert!(peak <= 1.0, "peak {peak}");
    assert!(peak >= 0.9, "made up only to {peak}");
}

/// The captured stereo frame `i` of a 16-channel output: a front-pair 1 kHz
/// tone at 0.5 folded to an eighth, plus channel 3's 200 Hz bursts of 120 ms,
/// each a (start in s, amplitude) pair, folded 12 dB over the front into both
/// sides as measured on the rig.
fn fold16(i: usize, bursts: &[(f64, f64)]) -> f32 {
    let t = i as f64 / RATE;
    let front = 0.5 / 8.0 * (2.0 * PI * 1000.0 * t).sin();
    let centre: f64 = bursts
        .iter()
        .filter(|&&(start, _)| t >= start && t < start + 0.12)
        .map(|&(start, amplitude)| {
            let envelope = 0.5 - 0.5 * (2.0 * PI * (t - start) / 0.12).cos();
            amplitude * envelope * (2.0 * PI * 200.0 * t).sin()
        })
        .sum();
    (front + 0.5 * centre) as f32
}

/// The front tone's amplitude per 50 ms window of the left channel, by a
/// single-bin transform at 1 kHz (whole cycles of 1 kHz and 200 Hz alike).
fn front_levels_db(out: &[f32]) -> Vec<f64> {
    const WINDOW: usize = 2400;
    out.chunks_exact(2 * WINDOW)
        .map(|window| {
            let (mut re, mut im) = (0.0f64, 0.0f64);
            for (n, frame) in window.chunks_exact(2).enumerate() {
                let phase = 2.0 * PI * 1000.0 * n as f64 / RATE;
                re += f64::from(frame[0]) * phase.cos();
                im += f64::from(frame[0]) * phase.sin();
            }
            let amplitude = 2.0 * re.hypot(im) / WINDOW as f64;
            20.0 * (amplitude / 0.5).log10()
        })
        .collect()
}

// covers: S490, S26
#[test]
fn centre_bursts_at_sixteen_channels_hold_the_front_tone_steady_and_it_comes_back() {
    // Speech rate: a 120 ms burst every 250 ms from 0.1 s to 4.1 s.
    let bursts: Vec<(f64, f64)> = (0..16).map(|k| (0.1 + 0.25 * f64::from(k), 0.5)).collect();
    hold_steady_and_come_back(&bursts);
}

// covers: S490
#[test]
fn quieter_words_further_apart_keep_the_hold_and_the_front_tone_steady() {
    // Dialogue: the loudest word first, then words 1 to 2 dB quieter with
    // 0.5 to 0.8 s between them, longer than the hold altogether.
    let mut bursts = vec![(0.1, 0.5)];
    let (mut start, mut k) = (0.1, 0);
    while start < 9.0 {
        start += 0.12 + if k % 2 == 0 { 0.5 } else { 0.8 };
        let quieter_db = [1.0, 2.0, 1.5][k % 3];
        bursts.push((start, 0.5 * 10f64.powf(-quieter_db / 20.0)));
        k += 1;
    }
    hold_steady_and_come_back(&bursts);
}

/// Plays `bursts` at 16 channels: nothing over full scale, the front tone
/// steady within 1 dB in any second from 0.5 s until the last burst, and back
/// within 0.5 dB of parity 15 s after it.
fn hold_steady_and_come_back(bursts: &[(f64, f64)]) {
    let bursts_end = bursts.last().unwrap().0 + 0.12;
    let total = ((bursts_end + 16.0) * RATE) as usize;
    let (mut control, mut processor) = equalizer();
    control.set_makeup_gain(makeup_gain(&whole_system(16)).0);
    let mut out = Vec::with_capacity(2 * total);
    for start in (0..total).step_by(BLOCK) {
        let mut block: Vec<f32> = (start..(start + BLOCK).min(total))
            .flat_map(|i| {
                let x = fold16(i, bursts);
                [x, x]
            })
            .collect();
        processor.process(&mut block);
        out.extend_from_slice(&block);
    }
    let peak = out.iter().fold(0.0f32, |p, x| p.max(x.abs()));
    assert!(peak <= 1.0, "peak {peak}");
    let levels = front_levels_db(&out);
    // 20 windows a second; the bursts' span from 0.5 s on, a second at a time.
    let during = &levels[10..(bursts_end * 20.0) as usize];
    let worst = during
        .windows(20)
        .map(|second| {
            let (low, high) = second
                .iter()
                .fold((f64::MAX, f64::MIN), |(l, h), &x| (l.min(x), h.max(x)));
            high - low
        })
        .fold(0.0f64, f64::max);
    let ducked = during.iter().fold(0.0f64, |l, &x| l.min(x));
    assert!(
        worst <= 1.0,
        "the front tone moved {worst:.2} dB within a second, ducked down to {ducked:.2} dB"
    );
    let back = levels
        .iter()
        .rposition(|x| x.abs() > 0.5)
        .map_or(0.0, |last| (last + 1) as f64 / 20.0);
    assert!(
        back <= bursts_end + 15.0,
        "back within 0.5 dB of parity only at {back:.2} s"
    );
}

// covers: S490
#[test]
fn outside_the_measured_case_the_factor_stays_one() {
    let law = whole_system(8);
    let (_, law_path) = makeup_gain(&law);
    let cases = [
        FoldFacts {
            stacked: true,
            ..law
        },
        FoldFacts { channels: 0, ..law },
        FoldFacts {
            os_major: MAKEUP_NEWEST_MACOS + 1,
            ..law
        },
    ];
    for facts in cases {
        let (factor, path) = makeup_gain(&facts);
        assert_eq!(factor, 1.0, "{facts:?}");
        assert_ne!(path, law_path, "{facts:?} names its own path");
    }
    assert_eq!(makeup_gain(&law).0, 4.0);
}

// covers: S490
#[test]
fn an_output_change_drops_the_factor_at_once_and_ramps_the_rise_without_a_click() {
    let (mut control, mut processor) = equalizer();
    let span = (0.002 * RATE).round() as usize;
    // Settled at 2 channels, then the output becomes a 16-channel one: the
    // fold is now 8 times quieter and the factor rises from 1 to 8.
    let folded = 0.5 / 8.0;
    let mut out = Vec::new();
    for (index, start) in (0..20 * BLOCK).step_by(BLOCK).enumerate() {
        if index == 10 {
            control.set_makeup_gain(makeup_gain(&whole_system(16)).0);
        }
        let amplitude = if index < 10 { 0.5 } else { folded };
        let mut block = sine(start, BLOCK, 37.5, amplitude);
        processor.process(&mut block);
        out.extend_from_slice(&block);
    }
    let tone = largest_step(&sine(0, 4 * BLOCK, 37.5, 0.5));
    let rise = largest_step(&out[2 * (10 * BLOCK + span)..]);
    assert!(rise <= 2.0 * tone, "step {rise} against the tone's {tone}");
    let settled = out[2 * (11 * BLOCK)..]
        .iter()
        .fold(0.0f32, |p, x| p.max(x.abs()));
    assert!((20.0 * (f64::from(settled) / 0.5).log10()).abs() <= 0.5);

    // Back to 2 channels: the very next frame plays at factor 1.
    control.set_makeup_gain(makeup_gain(&whole_system(2)).0);
    let input = sine(20 * BLOCK, BLOCK, 37.5, 0.5);
    let mut block = input.clone();
    processor.process(&mut block);
    assert_eq!(&block[2 * span..], &input[..input.len() - 2 * span]);
}

// covers: S492, S26
#[test]
fn summed_frames_over_full_scale_are_limited_and_the_rest_pass_bit_identical() {
    let (_, mut summed) = equalizer();
    summed.set_summed(true);
    let hot = run(&mut summed, 1000.0, 2.8);
    let peak = hot.iter().fold(0.0f32, |peak, &x| peak.max(x.abs()));
    assert!(peak <= 1.0, "summed frames left at {peak}");
    let (_, mut plain) = equalizer();
    let (_, mut summed) = equalizer();
    summed.set_summed(true);
    assert_eq!(run(&mut plain, 1000.0, 0.9), run(&mut summed, 1000.0, 0.9));
}

// covers: S492, S490, S26, S29
#[test]
fn a_sample_that_is_not_finite_plays_as_silence_and_the_music_around_it_keeps_its_level() {
    let span = (0.002 * RATE).round() as usize;
    for path in ["summed, eq off", "made up, eq off", "eq on"] {
        let played = |bad: f32| {
            let (mut control, mut processor) = equalizer();
            match path {
                "summed, eq off" => processor.set_summed(true),
                "made up, eq off" => control.set_makeup_gain(4.0),
                _ => control.set_settings(EqSettings {
                    enabled: true,
                    preamp_db: 0.0,
                    gains_db: [0.0; BAND_COUNT],
                }),
            }
            let mut out = Vec::new();
            for start in (0..4 * BLOCK).step_by(BLOCK) {
                let mut block = sine(start, BLOCK, 1000.0, 0.1);
                if start == 2 * BLOCK {
                    block[200] = bad;
                }
                processor.process(&mut block);
                out.extend_from_slice(&block);
            }
            out
        };
        let silent = played(0.0);
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let out = played(bad);
            let at = 2 * (2 * BLOCK + span) + 200;
            assert_eq!(out[at], 0.0, "{bad} on the path {path}");
            let moved = out.iter().zip(&silent).position(|(x, y)| x != y);
            assert_eq!(moved, None, "the music around {bad} on the path {path}");
        }
    }
}
