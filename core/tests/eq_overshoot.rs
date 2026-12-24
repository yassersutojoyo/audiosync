//! S26: |g × y| <= 1 for every touched frame, the clamp only a last net. The
//! limiter's gain has no lower bound, so a loud bass-heavy master through Bass
//! Boost, which peaks above the curve's sine peak, and a raised preamp on a flat
//! curve are limited, never hard-clipped, and a frame too big for float32 stays finite.

use audiosync_core::eq::{EqSettings, equalizer, preset};
use std::f64::consts::PI;

/// Left = `signal`, right = half of it, so right / (0.5 × linear) is the
/// limiter's gain on that frame, which both channels share.
fn run(signal: &[f64], settings: EqSettings, rate: f64) -> (Vec<f64>, Vec<f64>) {
    let (mut control, mut processor) = equalizer();
    assert!(control.set_sample_rate(rate));
    control.set_settings(settings);
    processor.process(&mut vec![0.0f32; 2 * 4096]);
    let (mut left, mut right) = (Vec::new(), Vec::new());
    for chunk in signal.chunks(512) {
        let mut block: Vec<f32> = chunk
            .iter()
            .flat_map(|&x| [x as f32, (x * 0.5) as f32])
            .collect();
        processor.process(&mut block);
        for frame in block.chunks(2) {
            left.push(f64::from(frame[0]));
            right.push(f64::from(frame[1]));
        }
    }
    (left, right)
}

/// A brickwalled bass line with a lead: two seconds at full scale.
fn loud_bass_master(rate: f64) -> Vec<f64> {
    (0..2 * rate as usize)
        .map(|i| {
            let t = i as f64 / rate;
            let x = (2.0 * PI * 55.0 * t).sin()
                + 0.5 * (2.0 * PI * 110.0 * t + 1.0).sin()
                + 0.3 * (2.0 * PI * 880.0 * t).sin();
            (1.6 * x).clamp(-1.0, 1.0)
        })
        .collect()
}

/// Plays the loud master with `settings` at three rates and fails on any
/// frame whose limited level, before the clamp, would pass full scale.
fn assert_never_clamped(preamp_db: f64, preset_id: &str) {
    for rate in [44_100.0, 48_000.0, 96_000.0] {
        let settings = EqSettings {
            enabled: true,
            preamp_db,
            gains_db: preset(preset_id).unwrap().gains_db,
        };
        let signal = loud_bass_master(rate);
        let (left, right) = run(&signal, settings, rate);
        let quiet: Vec<f64> = signal.iter().map(|x| x / 64.0).collect();
        let linear: Vec<f64> = run(&quiet, settings, rate)
            .0
            .iter()
            .map(|x| x * 64.0)
            .collect();
        let mut clipped = 0;
        let mut worst_db: f64 = 0.0;
        for i in 0..left.len() {
            if linear[i].abs() < 0.05 {
                continue;
            }
            let gain = right[i] / (0.5 * linear[i]);
            let wanted = (gain * linear[i]).abs();
            if wanted > 1.0001 {
                clipped += 1;
                worst_db = worst_db.max(20.0 * wanted.log10());
            }
        }
        assert_eq!(
            clipped,
            0,
            "{rate} Hz: {clipped} of {} frames hard-clipped by the clamp, up to {worst_db:.2} dB over full scale",
            left.len()
        );
    }
}

// covers: S26
#[test]
fn bass_boost_on_a_loud_master_never_reaches_the_clamp() {
    assert_never_clamped(0.0, "bassBoost");
}

// covers: S26
#[test]
fn a_raised_preamp_on_a_loud_master_never_reaches_the_clamp() {
    assert_never_clamped(3.0, "flat");
}

// covers: S26
#[test]
fn a_boosted_frame_too_big_for_float32_still_plays_finite() {
    let rate = 48_000.0;
    // A step out of silence: the gain falls from exactly 1 to exactly 0 unless
    // something keeps it above 0, and infinity times 0 is NaN.
    let huge = vec![3e38; rate as usize / 10];
    let settings = EqSettings {
        enabled: true,
        preamp_db: 3.0,
        gains_db: preset("flat").unwrap().gains_db,
    };
    let (left, right) = run(&huge, settings, rate);
    let bad = left.iter().chain(&right).filter(|x| !x.is_finite()).count();
    assert_eq!(bad, 0, "{bad} samples not finite");
}
