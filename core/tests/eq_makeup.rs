//! Make-up gain for a capture macOS folded from a multichannel output (S488).

use std::f64::consts::PI;

use audiosync_core::eq::{
    BAND_COUNT, EqProcessor, EqSettings, FoldFacts, FoldSource, MAKEUP_NEWEST_MACOS, equalizer,
    makeup_gain,
};

const BLOCK: usize = 512;
const RATE: f64 = 48_000.0;

fn whole_system(channels: u32) -> FoldFacts {
    FoldFacts {
        source: FoldSource::WholeSystem,
        output_streams: 1,
        channels,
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

// covers: S488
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

// covers: S488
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

// covers: S488, S26
#[test]
fn hot_surround_content_after_make_up_stays_under_full_scale_through_the_limiter() {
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
    let taken = control.take_gain_reduction_db();
    assert!(
        taken >= 20.0 * 2.0f64.log10(),
        "the limiter took {taken:.2} dB"
    );
}

// covers: S488
#[test]
fn outside_the_measured_case_the_factor_stays_one() {
    let law = whole_system(8);
    let (_, law_path) = makeup_gain(&law);
    let cases = [
        FoldFacts {
            output_streams: 2,
            ..law
        },
        FoldFacts {
            output_streams: 0,
            ..law
        },
        FoldFacts { channels: 0, ..law },
        FoldFacts {
            source: FoldSource::ChosenApps,
            ..law
        },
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

// covers: S488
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
