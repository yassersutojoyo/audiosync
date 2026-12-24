//! Equalizer behavior (spec section 3).

use std::f64::consts::PI;

use audiosync_core::eq::{
    BAND_CENTERS_HZ, BAND_COUNT, BAND_Q, Biquad, CurveMatch, DEFAULT_SAMPLE_RATE, EqControl,
    EqProcessor, EqSettings, MAX_CENTER_RATIO, MAX_CURVE_NAME_CHARS, MAX_USER_CURVES, PRESETS,
    UserCurve, cascade_peak_db, delete_curve, design_bands, equalizer, matching_curve, preset,
    quantize_gain_db, rename_curve, sanitized_curves, save_curve,
};
use audiosync_core::volume::gain_for_position;
use proptest::prelude::*;

const BLOCK: usize = 512;

fn enabled(gains_db: [f64; BAND_COUNT], preamp_db: f64) -> EqSettings {
    EqSettings {
        enabled: true,
        preamp_db,
        gains_db,
    }
}

fn with_band(band: usize, gain_db: f64) -> [f64; BAND_COUNT] {
    let mut gains = [0.0; BAND_COUNT];
    gains[band] = gain_db;
    gains
}

/// A stereo sine block starting at frame `start`.
fn sine(start: usize, frames: usize, freq: f64, rate: f64, amplitude: f64) -> Vec<f32> {
    (start..start + frames)
        .flat_map(|i| {
            let x = (amplitude * (2.0 * PI * freq * i as f64 / rate).sin()) as f32;
            [x, x]
        })
        .collect()
}

/// The spec's measurement (S32): a sine at `amplitude` for 1 s in 512-frame
/// blocks, RMS over the settled second half, output against input, in dB.
fn measure_db(processor: &mut EqProcessor, rate: f64, freq: f64, amplitude: f64) -> f64 {
    let total = rate as usize;
    let (mut energy_in, mut energy_out) = (0.0f64, 0.0f64);
    for start in (0..total).step_by(BLOCK) {
        let frames = BLOCK.min(total - start);
        let input = sine(start, frames, freq, rate, amplitude);
        let mut block = input.clone();
        processor.process(&mut block);
        if start >= total / 2 {
            for (x, y) in input.iter().zip(&block).step_by(2) {
                energy_in += f64::from(*x).powi(2);
                energy_out += f64::from(*y).powi(2);
            }
        }
    }
    10.0 * (energy_out / energy_in).log10()
}

/// Past the on ramp of S28: silence through zeroed filters leaves them zeroed.
fn configured(rate: f64, settings: EqSettings) -> (EqControl, EqProcessor) {
    let (mut control, mut processor) = equalizer();
    assert!(control.set_sample_rate(rate));
    control.set_settings(settings);
    processor.process(&mut vec![0.0f32; 2 * 4096]);
    (control, processor)
}

/// The limiter's lookahead of S26, in frames: every frame plays this late.
fn lookahead(fs: f64) -> usize {
    (0.002 * fs).round() as usize
}

/// The spec's coefficient formulas, written out independently (S25).
fn spec_peaking(center: f64, gain_db: f64, fs: f64) -> [f64; 5] {
    let f = center.min(0.45 * fs);
    let a = 10f64.powf(gain_db / 40.0);
    let w0 = 2.0 * PI * f / fs;
    let alpha = w0.sin() / (2.0 * 1.41);
    let a0 = 1.0 + alpha / a;
    [
        (1.0 + alpha * a) / a0,
        -2.0 * w0.cos() / a0,
        (1.0 - alpha * a) / a0,
        -2.0 * w0.cos() / a0,
        (1.0 - alpha / a) / a0,
    ]
}

/// Magnitude response of one biquad at `freq`, in dB.
fn response_db(band: &Biquad, freq: f64, fs: f64) -> f64 {
    let w = 2.0 * PI * freq / fs;
    let (c1, s1, c2, s2) = (w.cos(), -w.sin(), (2.0 * w).cos(), -(2.0 * w).sin());
    let num = (
        band.b0 + band.b1 * c1 + band.b2 * c2,
        band.b1 * s1 + band.b2 * s2,
    );
    let den = (
        1.0 + band.a1 * c1 + band.a2 * c2,
        band.a1 * s1 + band.a2 * s2,
    );
    10.0 * ((num.0 * num.0 + num.1 * num.1) / (den.0 * den.0 + den.1 * den.1)).log10()
}

/// A plain float64 transposed-direct-form-II reference of S26.
struct Reference {
    bands: [[f64; 5]; BAND_COUNT],
    preamp: f64,
    state: [[(f64, f64); BAND_COUNT]; 2],
    /// The linear 10 ms preamp ramp after a retune (S31): from, frames played, length.
    ramp: (f64, u64, u64),
    /// The frames the limiter holds back (S26).
    delay: std::collections::VecDeque<[f32; 2]>,
}

impl Reference {
    fn new(settings: &EqSettings, fs: f64) -> Reference {
        Reference {
            bands: std::array::from_fn(|i| {
                spec_peaking(BAND_CENTERS_HZ[i], settings.gains_db[i], fs)
            }),
            preamp: 10f64.powf(settings.preamp_db / 20.0),
            state: [[(0.0, 0.0); BAND_COUNT]; 2],
            ramp: (0.0, u64::MAX, 1),
            delay: vec![[0.0; 2]; lookahead(fs)].into(),
        }
    }

    fn retune(&mut self, settings: &EqSettings, fs: f64) {
        let (state, ramp, from, old) = (self.state, self.ramp, self.ramped(), self.preamp);
        let delay = std::mem::take(&mut self.delay);
        *self = Reference::new(settings, fs);
        self.state = state;
        self.delay = delay;
        self.ramp = if self.preamp == old {
            ramp
        } else {
            (from, 0, (0.010 * fs).round() as u64)
        };
    }

    fn ramped(&self) -> f64 {
        let (from, done, full) = self.ramp;
        if done >= full {
            self.preamp
        } else {
            from + (self.preamp - from) * (done as f64 / full as f64)
        }
    }

    /// Below full scale, where the limiter's gain stays exactly 1.
    fn process(&mut self, block: &mut [f32]) {
        for frame in block.chunks_exact_mut(2) {
            self.ramp.1 = self.ramp.1.saturating_add(1);
            let preamp = self.ramped();
            let mut equalized = [0.0f32; 2];
            for (channel, sample) in frame.iter().enumerate() {
                let mut y = f64::from(*sample) * preamp;
                for (c, z) in self.bands.iter().zip(self.state[channel].iter_mut()) {
                    let x = y;
                    y = c[0] * x + z.0;
                    z.0 = c[1] * x - c[3] * y + z.1;
                    z.1 = c[2] * x - c[4] * y;
                }
                equalized[channel] = y as f32;
            }
            self.delay.push_back(equalized);
            let played = self.delay.pop_front().unwrap_or_default();
            for (sample, x) in frame.iter_mut().zip(played) {
                *sample = x.clamp(-1.0, 1.0);
            }
        }
    }
}

// covers: S22
#[test]
fn ten_bands_centered_from_32_hz_to_16_khz_in_ascending_order() {
    assert_eq!(BAND_COUNT, 10);
    assert_eq!(
        BAND_CENTERS_HZ,
        [
            32.0, 64.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16_000.0
        ]
    );
    assert!(BAND_CENTERS_HZ.windows(2).all(|pair| pair[0] < pair[1]));
}

// covers: S23
#[test]
fn the_host_quantizes_to_half_db_steps_between_minus_and_plus_12_db() {
    assert_eq!(quantize_gain_db(3.2), 3.0);
    assert_eq!(quantize_gain_db(3.3), 3.5);
    assert_eq!(quantize_gain_db(-0.1), 0.0);
    assert!(quantize_gain_db(-0.1).is_sign_positive());
    assert_eq!(quantize_gain_db(12.4), 12.0);
    assert_eq!(quantize_gain_db(-40.0), -12.0);
    assert_eq!(quantize_gain_db(f64::INFINITY), 12.0);
    assert_eq!(quantize_gain_db(f64::NAN), 0.0);
    let settings = enabled(with_band(2, 7.26), 13.0).quantized();
    assert_eq!(settings.gains_db[2], 7.5);
    assert_eq!(settings.preamp_db, 12.0);
}

// covers: S23
#[test]
fn the_dsp_applies_any_finite_gain_it_is_given() {
    // +18 dB is outside the host's range, yet the DSP applies it.
    let settings = enabled(with_band(5, 18.0), 0.0);
    let (control, mut processor) = configured(48_000.0, settings);
    assert_eq!(control.settings().gains_db[5], 18.0);
    let measured = measure_db(&mut processor, 48_000.0, 1000.0, 0.02);
    assert!((measured - 18.0).abs() < 0.2, "measured {measured:.2} dB");
    // A non-finite value counts as 0 dB.
    let (control, mut processor) =
        configured(48_000.0, enabled(with_band(5, f64::NAN), f64::INFINITY));
    assert_eq!(control.settings().gains_db[5], 0.0);
    assert_eq!(control.settings().preamp_db, 0.0);
    assert!(measure_db(&mut processor, 48_000.0, 1000.0, 0.25).abs() < 0.01);
}

// covers: S24
#[test]
fn settings_start_disabled_flat_and_at_unity_preamp() {
    let defaults = EqSettings::default();
    assert!(!defaults.enabled);
    assert_eq!(defaults.preamp_db, 0.0);
    assert_eq!(defaults.gains_db, [0.0; BAND_COUNT]);
    let (control, _) = equalizer();
    assert_eq!(control.settings(), defaults);
}

// covers: S25
#[test]
fn bands_are_rbj_peaking_filters_with_q_141() {
    assert_eq!(BAND_Q, 1.41);
    assert_eq!(MAX_CENTER_RATIO, 0.45);
    for fs in [8_000.0, 32_000.0, 44_100.0, 48_000.0, 96_000.0, 192_000.0] {
        for gain in [-12.0, -3.5, 0.0, 6.0, 12.0] {
            for (band, center) in BAND_CENTERS_HZ.iter().enumerate() {
                let designed = Biquad::peaking(*center, gain, fs);
                let spec = spec_peaking(*center, gain, fs);
                let got = [
                    designed.b0,
                    designed.b1,
                    designed.b2,
                    designed.a1,
                    designed.a2,
                ];
                assert_eq!(got, spec, "band {band} at {fs} Hz, {gain} dB");
                assert_eq!(designed.b1, designed.a1);
                // A peaking filter has exactly its gain at its (limited) center,
                // and 0 dB at DC.
                let f = center.min(0.45 * fs);
                assert!((response_db(&designed, f, fs) - gain).abs() < 1e-9);
                assert!(response_db(&designed, 0.0, fs).abs() < 1e-9);
            }
        }
    }
    // Above 0.45 × fs the design frequency is limited: at 32 kHz the 16 kHz band
    // is designed at 14.4 kHz.
    assert_eq!(
        Biquad::peaking(16_000.0, 6.0, 32_000.0),
        Biquad::peaking(14_400.0, 6.0, 32_000.0)
    );
    assert_eq!(
        design_bands(&PRESETS[1].gains_db, 48_000.0)[0],
        Biquad::peaking(32.0, 6.0, 48_000.0)
    );
}

// covers: S2, S26
#[test]
fn each_channel_runs_its_own_cascade_in_float64_and_is_clamped() {
    let settings = enabled(PRESETS[10].gains_db, -2.0);
    let (_control, mut processor) = configured(44_100.0, settings);
    let mut reference = Reference::new(&settings, 44_100.0);
    for start in (0..44_100).step_by(BLOCK) {
        // L carries a sine, R a different one: separate state per channel.
        let mut block: Vec<f32> = (start..start + BLOCK)
            .flat_map(|i| {
                let t = i as f64 / 44_100.0;
                [
                    (0.3 * (2.0 * PI * 70.0 * t).sin()) as f32,
                    (0.2 * (2.0 * PI * 5000.0 * t).sin()) as f32,
                ]
            })
            .collect();
        let mut expected = block.clone();
        processor.process(&mut block);
        reference.process(&mut expected);
        assert_eq!(block, expected, "block at frame {start}");
    }
    // One silent channel stays exactly silent next to a loud one.
    let mut block: Vec<f32> = sine(0, BLOCK, 440.0, 44_100.0, 0.5)
        .chunks_exact(2)
        .flat_map(|frame| [frame[0], 0.0])
        .collect();
    let (_control, mut fresh) = configured(44_100.0, settings);
    fresh.process(&mut block);
    assert!(block.iter().skip(1).step_by(2).all(|&r| r == 0.0));
    // The output never passes full scale.
    let (_control, mut loud) = configured(48_000.0, enabled([12.0; BAND_COUNT], 12.0));
    let mut block = sine(0, 4096, 1000.0, 48_000.0, 0.9);
    loud.process(&mut block);
    let peak = block.iter().fold(0.0f32, |peak, x| peak.max(x.abs()));
    assert!(peak <= 1.0 && peak > 0.9, "peak {peak}");
}

// covers: S27, S123
#[test]
fn disabled_only_delays_the_buffer() {
    let (mut control, mut processor) = equalizer();
    control.set_settings(EqSettings {
        enabled: false,
        preamp_db: -12.0,
        gains_db: [12.0; BAND_COUNT],
    });
    let payload_nan = f32::from_bits(0x7fc0_1234);
    let mut block = vec![
        1.5,
        -3.0,
        payload_nan,
        f32::INFINITY,
        f32::NEG_INFINITY,
        -0.0,
        0.25,
        1e-40,
    ];
    let before: Vec<u32> = block.iter().map(|x| x.to_bits()).collect();
    let delay = 2 * lookahead(48_000.0);
    block.resize(delay + block.len(), 0.0);
    processor.process(&mut block);
    let after: Vec<u32> = block.iter().map(|x| x.to_bits()).collect();
    assert!(
        after[..delay].iter().all(|&x| x == 0),
        "2 ms of silence first"
    );
    assert_eq!(
        after[delay..],
        before[..],
        "no preamp, no filtering, no clamping"
    );
    assert_eq!(control.nan_resets(), 0);
    assert_eq!(control.take_gain_reduction_db(), 0.0);
}

// covers: S28
#[test]
fn the_first_enabled_block_after_being_disabled_starts_from_zero_state() {
    let settings = enabled(PRESETS[1].gains_db, 0.0);
    let (mut control, mut processor) = configured(48_000.0, settings);
    let mut loud = sine(0, BLOCK, 50.0, 48_000.0, 0.5);
    processor.process(&mut loud);
    // Without a disable, the filters ring on into silence.
    let mut silence = vec![0.0f32; BLOCK * 2];
    processor.process(&mut silence);
    assert!(silence.iter().any(|&x| x != 0.0), "state carries over");

    processor.process(&mut sine(BLOCK, BLOCK, 50.0, 48_000.0, 0.5));
    control.set_settings(EqSettings {
        enabled: false,
        ..settings
    });
    processor.process(&mut vec![0.3f32; BLOCK * 2]);
    control.set_settings(settings);
    let mut silence = vec![0.0f32; BLOCK * 2];
    processor.process(&mut silence);
    let held = 2 * lookahead(48_000.0);
    assert!(
        silence[held..].iter().all(|&x| x == 0.0),
        "stale state was zeroed"
    );
}

// covers: S26, S29, S123
#[test]
fn a_broken_sample_rings_out_like_a_zero_resets_nothing_and_leaves_silence_silent() {
    for poison in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let settings = enabled(PRESETS[5].gains_db, 3.0);
        let (control, mut processor) = configured(48_000.0, settings);
        let mut quiet = vec![0.0f32; BLOCK * 2];
        quiet[200] = poison;
        processor.process(&mut quiet);
        assert!(quiet.iter().all(|&x| x == 0.0), "{poison} in silence");

        let mut reference = Reference::new(&settings, 48_000.0);
        for start in [0, BLOCK] {
            // L: sine, then the poison at frame 100, then silence. R: the sine throughout.
            let mut block = sine(start, BLOCK, 300.0, 48_000.0, 0.3);
            if start == BLOCK {
                for frame in 100..BLOCK {
                    block[2 * frame] = 0.0;
                }
            }
            let mut expected = block.clone();
            reference.process(&mut expected);
            if start == BLOCK {
                block[200] = poison;
            }
            processor.process(&mut block);
            assert!(block == expected, "{poison} in the block from {start}");
        }
        assert_eq!(control.nan_resets(), 0);
    }
}

// covers: S26, S29
#[test]
fn a_broken_sample_under_a_boosted_curve_leaves_the_music_around_it_alone() {
    const PERIOD: usize = 768;
    let boosted = enabled(with_band(1, 12.0), 0.0);
    // One 62.5 Hz period is 768 frames: its peak is at 192, its zero crossing at 384.
    for at in [192, 384] {
        for channels in [&[0usize][..], &[1], &[0, 1]] {
            let played = |sample: Option<f32>| {
                let (_control, mut processor) = configured(48_000.0, boosted);
                let mut out = Vec::new();
                for period in 0..10 {
                    let mut block = sine(period * PERIOD, PERIOD, 62.5, 48_000.0, 0.2);
                    if let (5, Some(sample)) = (period, sample) {
                        for channel in channels {
                            block[2 * at + channel] = sample;
                        }
                    }
                    processor.process(&mut block);
                    out.extend(block);
                }
                out
            };
            let (clean, zeroed) = (played(None), played(Some(0.0)));
            let hit = 5 * PERIOD + at + lookahead(48_000.0);
            for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                let out = played(Some(bad));
                let mut worst = 0.0f32;
                for (index, (x, y)) in out.iter().zip(&clean).enumerate() {
                    if !channels.contains(&(index % 2)) {
                        assert_eq!(x, y, "the other channel, {bad} at {at}");
                    } else if index / 2 != hit {
                        worst = worst.max((x - y).abs());
                    }
                }
                assert!(
                    worst <= 0.002,
                    "{bad} at {at} on {channels:?} moved the 0.8 tone by {worst}"
                );
                assert!(out == zeroed, "{bad} at {at} counts as 0");
            }
        }
    }
}

// covers: S125
#[test]
fn finite_input_after_a_non_finite_one_is_finite_within_one_block() {
    let (_control, mut processor) = configured(48_000.0, enabled([12.0; BAND_COUNT], 12.0));
    let mut poisoned = vec![f32::NAN; BLOCK * 2];
    processor.process(&mut poisoned);
    assert!(poisoned.iter().all(|&x| x == 0.0));
    let mut next = sine(0, BLOCK, 1000.0, 48_000.0, 0.5);
    processor.process(&mut next);
    assert!(next.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
}

// covers: S30, S140
#[test]
fn the_rate_defaults_to_48_khz_and_a_change_recomputes_and_zeroes_state() {
    let (mut control, mut processor) = equalizer();
    assert_eq!(control.sample_rate(), DEFAULT_SAMPLE_RATE);
    assert_eq!(DEFAULT_SAMPLE_RATE, 48_000.0);
    let settings = enabled(with_band(5, 6.0), 0.0);
    control.set_settings(settings);
    assert_eq!(control.bands(), design_bands(&settings.gains_db, 48_000.0));

    // A new rate recomputes the coefficients and zeroes all state.
    processor.process(&mut sine(0, BLOCK, 1000.0, 48_000.0, 0.5));
    assert!(control.set_sample_rate(44_100.0));
    assert_eq!(control.sample_rate(), 44_100.0);
    assert_eq!(control.bands(), design_bands(&settings.gains_db, 44_100.0));
    let mut silence = vec![0.0f32; BLOCK * 2];
    processor.process(&mut silence);
    assert!(silence.iter().all(|&x| x == 0.0));
    let measured = measure_db(&mut processor, 44_100.0, 1000.0, 0.25);
    assert!(
        (measured - 6.0).abs() < 0.2,
        "measured {measured:.2} dB at 44.1 kHz"
    );

    for bad in [0.0, -48_000.0, f64::NAN, f64::INFINITY] {
        assert!(!control.set_sample_rate(bad));
        assert_eq!(control.sample_rate(), 44_100.0);
    }
}

// covers: S30
#[test]
fn a_capture_reopened_at_the_same_rate_starts_from_zeroed_state_with_the_same_curve() {
    let settings = enabled(with_band(0, 12.0), 0.0);
    let (mut control, mut processor) = configured(48_000.0, settings);
    processor.process(&mut sine(0, BLOCK, 40.0, 48_000.0, 0.9));
    assert!(control.set_sample_rate(48_000.0));
    let mut silence = vec![0.0f32; BLOCK * 2];
    processor.process(&mut silence);
    assert!(silence.iter().all(|&x| x == 0.0));
    assert_eq!(control.settings(), settings);
    assert_eq!(control.bands(), design_bands(&settings.gains_db, 48_000.0));
}

// covers: S16
#[test]
fn every_capture_rate_from_8_to_384_khz_gives_stable_filters() {
    let rates = [
        8_000.0, 11_025.0, 16_000.0, 22_050.0, 32_000.0, 44_100.0, 48_000.0, 88_200.0, 96_000.0,
        176_400.0, 192_000.0, 352_800.0, 384_000.0,
    ];
    for fs in rates {
        for gains in [
            [12.0; BAND_COUNT],
            [-12.0; BAND_COUNT],
            PRESETS[10].gains_db,
        ] {
            for band in design_bands(&gains, fs) {
                // Both poles inside the unit circle.
                assert!(
                    band.a2.abs() < 1.0 && band.a1.abs() < 1.0 + band.a2,
                    "{fs} Hz: {band:?}"
                );
            }
        }
        let (_control, mut processor) = configured(fs, enabled(PRESETS[10].gains_db, 0.0));
        let mut block = sine(0, BLOCK, 440.0, fs, 0.5);
        processor.process(&mut block);
        assert!(block.iter().all(|x| x.is_finite()));
    }
}

// covers: S31
#[test]
fn a_change_takes_effect_at_the_next_block_and_keeps_filter_state() {
    let first = enabled(PRESETS[1].gains_db, 0.0);
    let second = enabled(PRESETS[3].gains_db, -4.0);
    let (mut control, mut processor) = configured(48_000.0, first);
    let mut reference = Reference::new(&first, 48_000.0);
    let mut block = sine(0, BLOCK, 200.0, 48_000.0, 0.4);
    let mut expected = block.clone();
    processor.process(&mut block);
    reference.process(&mut expected);
    assert_eq!(block, expected);

    control.set_settings(second);
    reference.retune(&second, 48_000.0);
    for start in (BLOCK..BLOCK * 8).step_by(BLOCK) {
        let mut block = sine(start, BLOCK, 200.0, 48_000.0, 0.4);
        let mut expected = block.clone();
        processor.process(&mut block);
        reference.process(&mut expected);
        assert_eq!(
            block, expected,
            "new coefficients, same state, from the block boundary on"
        );
    }
    // Toggling the flag together with new gains also applies as one change,
    // bypassed once the off ramp (S27) is over.
    control.set_settings(EqSettings {
        enabled: false,
        ..first
    });
    processor.process(&mut sine(0, 4096, 200.0, 48_000.0, 0.4));
    let mut untouched = sine(4096, BLOCK, 200.0, 48_000.0, 0.4);
    processor.process(&mut untouched);
    let held = lookahead(48_000.0);
    assert_eq!(untouched, sine(4096 - held, BLOCK, 200.0, 48_000.0, 0.4));
}

// covers: S26, S31
#[test]
fn a_curve_change_ramps_the_preamp_instead_of_stepping_it() {
    let flat = enabled([0.0; BAND_COUNT], 0.0);
    let bass = enabled(preset("bassBoost").unwrap().gains_db, -6.0);
    let (mut control, mut processor) = configured(48_000.0, flat);
    let mut reference = Reference::new(&flat, 48_000.0);
    // A 37.5 Hz cosine peaks every 1280 frames, so the change at frame 5120
    // lands on a peak, where the 6 dB preamp change steps furthest.
    let input: Vec<f32> = (0..40 * BLOCK)
        .flat_map(|i| {
            let x = (0.5 * (2.0 * PI * 37.5 * i as f64 / 48_000.0).cos()) as f32;
            [x, x]
        })
        .collect();
    let mut output = Vec::with_capacity(input.len());
    let mut expected = Vec::with_capacity(input.len());
    for (index, chunk) in input.chunks(2 * BLOCK).enumerate() {
        if index == 10 {
            control.set_settings(bass);
            reference.retune(&bass, 48_000.0);
        }
        let mut block = chunk.to_vec();
        processor.process(&mut block);
        output.extend_from_slice(&block);
        let mut block = chunk.to_vec();
        reference.process(&mut block);
        expected.extend_from_slice(&block);
    }
    assert_eq!(
        output, expected,
        "a linear preamp ramp of 10 ms, 480 frames"
    );
    let tone = largest_step(&input);
    let worst = largest_step(&output[2 * lookahead(48_000.0)..]);
    // The new filters swell the bass in over the first frames at up to about
    // three times the tone's slope; a stepped preamp jumped by 0.28.
    assert!(
        worst <= 4.0 * tone,
        "step {worst} against the tone's {tone}"
    );
}

// covers: S32
#[test]
fn measured_response_matches_the_reference_measurements() {
    let (_c, mut flat) = configured(48_000.0, enabled([0.0; BAND_COUNT], 0.0));
    let db = measure_db(&mut flat, 48_000.0, 1000.0, 0.25);
    assert!(db.abs() <= 0.05, "flat: {db:.3} dB");

    let band5 = enabled(with_band(5, 6.0), 0.0);
    let (_c, mut processor) = configured(48_000.0, band5);
    let db = measure_db(&mut processor, 48_000.0, 1000.0, 0.25);
    assert!((db - 6.0).abs() <= 0.2, "+6 dB band at 1 kHz: {db:.3} dB");

    let (_c, mut processor) = configured(44_100.0, band5);
    let db = measure_db(&mut processor, 44_100.0, 1000.0, 0.25);
    assert!(
        (db - 6.0).abs() <= 0.2,
        "+6 dB band at 1 kHz, 44.1 kHz: {db:.3} dB"
    );

    let (_c, mut processor) = configured(48_000.0, band5);
    let db = measure_db(&mut processor, 48_000.0, 8000.0, 0.25);
    assert!(db.abs() <= 0.5, "+6 dB band at 8 kHz: {db:.3} dB");

    let bass = preset("bassBoost").unwrap();
    let boost = enabled(bass.gains_db, 0.0);
    let (_c, mut processor) = configured(48_000.0, boost);
    let db = measure_db(&mut processor, 48_000.0, 40.0, 0.25);
    assert!(db > 5.0, "Bass Boost at 40 Hz: {db:.3} dB");

    let (_c, mut preamp) = configured(48_000.0, enabled([0.0; BAND_COUNT], -6.0));
    let db = measure_db(&mut preamp, 48_000.0, 1000.0, 0.25);
    assert!((db + 6.0).abs() <= 0.1, "preamp −6 dB: {db:.3} dB");

    let (_c, mut off) = configured(
        48_000.0,
        EqSettings {
            enabled: false,
            ..enabled(with_band(5, 6.0), -6.0)
        },
    );
    let db = measure_db(&mut off, 48_000.0, 1000.0, 0.25);
    assert!(db.abs() <= 0.01, "disabled: {db:.3} dB");
}

// covers: S33
#[test]
fn twelve_presets_with_unique_ids_in_menu_order() {
    let ids: Vec<&str> = PRESETS.iter().map(|preset| preset.id).collect();
    assert_eq!(
        ids,
        [
            "flat",
            "bassBoost",
            "bassCut",
            "trebleBoost",
            "vocal",
            "rock",
            "pop",
            "jazz",
            "classical",
            "electronic",
            "loudness",
            "smallSpeakers"
        ]
    );
    for preset_entry in &PRESETS {
        assert_eq!(preset_entry.gains_db.len(), BAND_COUNT);
        assert_eq!(preset(preset_entry.id), Some(preset_entry));
    }
    assert_eq!(preset("missing"), None);
}

// covers: S33
#[test]
fn reset_reads_flat_and_zeroes_the_preamp() {
    let mut settings = enabled(preset("rock").unwrap().gains_db, -4.5);
    settings.reset();
    assert!(settings.enabled, "Reset leaves the switch alone");
    assert_eq!(settings.preamp_db, 0.0);
    assert_eq!(settings.gains_db, preset("flat").unwrap().gains_db);
}

// covers: S270
#[test]
fn a_saved_curve_keeps_its_gains_and_matches_before_the_presets() {
    let mut curves = Vec::new();
    let mine = [1.0, 1.5, 2.0, 0.0, -0.5, 0.0, 0.0, 1.0, 2.0, 3.0];
    assert_eq!(save_curve(&mut curves, "  Desk  ", &mine), Some(0));
    assert_eq!(curves[0].name, "Desk");
    assert_eq!(matching_curve(&mine, &curves), Some(CurveMatch::User(0)));
    let rock = preset("rock").unwrap().gains_db;
    assert_eq!(save_curve(&mut curves, "Rocky", &rock), Some(1));
    assert_eq!(
        matching_curve(&rock, &curves),
        Some(CurveMatch::User(1)),
        "a saved curve keeps its name over a preset with its gains"
    );
    assert_eq!(matching_curve(&[0.5; BAND_COUNT], &curves), None);

    let mut settings = enabled([0.0; BAND_COUNT], -6.0);
    settings.gains_db = curves[0].gains_db;
    assert_eq!(settings.preamp_db, -6.0, "a curve never carries a preamp");
    assert_eq!(
        matching_curve(&settings.gains_db, &curves),
        Some(CurveMatch::User(0))
    );
}

// covers: S270
#[test]
fn saving_under_a_taken_name_replaces_that_curve_and_names_are_checked() {
    let mut curves = Vec::new();
    assert_eq!(save_curve(&mut curves, "Desk", &[1.0; BAND_COUNT]), Some(0));
    assert_eq!(
        save_curve(&mut curves, "Couch", &[2.0; BAND_COUNT]),
        Some(1)
    );
    assert_eq!(save_curve(&mut curves, "desk", &[3.3; BAND_COUNT]), Some(0));
    assert_eq!(curves.len(), 2);
    assert_eq!(curves[0].name, "desk");
    assert_eq!(
        curves[0].gains_db, [3.5; BAND_COUNT],
        "on the controls' steps"
    );
    assert_eq!(save_curve(&mut curves, "   ", &[0.0; BAND_COUNT]), None);
    let long = "x".repeat(MAX_CURVE_NAME_CHARS + 5);
    let index = save_curve(&mut curves, &long, &[0.0; BAND_COUNT]).unwrap();
    assert_eq!(curves[index].name.chars().count(), MAX_CURVE_NAME_CHARS);

    assert!(
        !rename_curve(&mut curves, 1, "DESK"),
        "another curve has it"
    );
    assert!(!rename_curve(&mut curves, 1, " "));
    assert!(!rename_curve(&mut curves, 9, "Attic"));
    assert!(
        rename_curve(&mut curves, 1, "COUCH"),
        "its own name in other case"
    );
    assert!(rename_curve(&mut curves, 1, "Attic"));
    assert_eq!(curves[1].name, "Attic");

    assert!(delete_curve(&mut curves, 0));
    assert_eq!(curves[0].name, "Attic");
    assert!(!delete_curve(&mut curves, 5));
}

// covers: S270
#[test]
fn the_list_is_capped_and_stored_curves_are_cleaned_on_reading() {
    let mut curves = Vec::new();
    for n in 0..MAX_USER_CURVES {
        assert!(save_curve(&mut curves, &format!("c{n}"), &[0.0; BAND_COUNT]).is_some());
    }
    assert_eq!(
        save_curve(&mut curves, "one more", &[0.0; BAND_COUNT]),
        None
    );
    assert_eq!(
        save_curve(&mut curves, "C3", &[1.0; BAND_COUNT]),
        Some(3),
        "a full list still takes new gains for a name it has"
    );

    let mut odd = [0.0; BAND_COUNT];
    odd[0] = f64::NAN;
    odd[1] = 30.0;
    let read = sanitized_curves([
        UserCurve {
            name: " A ".into(),
            gains_db: odd,
        },
        UserCurve {
            name: "".into(),
            gains_db: [1.0; BAND_COUNT],
        },
        UserCurve {
            name: "a".into(),
            gains_db: [2.0; BAND_COUNT],
        },
        UserCurve {
            name: "B".into(),
            gains_db: [0.25; BAND_COUNT],
        },
    ]);
    assert_eq!(read.len(), 2);
    assert_eq!(read[0].name, "A");
    assert_eq!(read[0].gains_db[0], 0.0);
    assert_eq!(read[0].gains_db[1], 12.0);
    assert_eq!(read[1].gains_db[0], quantize_gain_db(0.25));
}

// covers: S7, S34
#[test]
fn a_block_is_equalized_once_in_place_and_both_consumers_get_the_same_samples() {
    let settings = enabled(with_band(5, 6.0), 0.0);
    let (_c, mut processor) = configured(48_000.0, settings);
    let mut reference = Reference::new(&settings, 48_000.0);
    let mut block = sine(0, BLOCK, 1000.0, 48_000.0, 0.25);
    let mut expected = block.clone();
    reference.process(&mut expected);
    let mut to_ring = Vec::new();
    let mut to_airplay = Vec::new();
    processor.equalize_and_deliver(
        &mut block,
        |samples| to_ring.extend_from_slice(samples),
        |samples| to_airplay.extend_from_slice(samples),
    );
    assert_eq!(block, expected, "equalized once, in place");
    let bits = |samples: &[f32]| samples.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&to_ring), bits(&block));
    assert_eq!(
        bits(&to_airplay),
        bits(&block),
        "bit-identical for the ring and the AirPlay leg"
    );
}

/// P of S26: the largest gain of the ten bands in series on the 1/12-octave
/// grid from 20 Hz to 20 kHz, in dB.
fn grid_peak_db(gains_db: &[f64; BAND_COUNT], fs: f64) -> f64 {
    let bands = design_bands(gains_db, fs);
    (0..)
        .map(|k| 20.0 * 2f64.powf(f64::from(k) / 12.0))
        .take_while(|&f| f <= 20_000.0)
        .map(|f| bands.iter().map(|b| response_db(b, f, fs)).sum::<f64>())
        .fold(f64::NEG_INFINITY, f64::max)
}

/// Largest change between neighbouring frames on either channel.
fn largest_step(interleaved: &[f32]) -> f32 {
    let frames: Vec<&[f32]> = interleaved.chunks_exact(2).collect();
    frames
        .windows(2)
        .flat_map(|pair| [pair[1][0] - pair[0][0], pair[1][1] - pair[0][1]])
        .fold(0.0f32, |step, d| step.max(d.abs()))
}

// covers: S26
#[test]
fn bass_boost_on_a_full_scale_33_hz_sine_stays_under_full_scale_and_above_the_fixed_cut() {
    let bass = preset("bassBoost").unwrap();
    let peak_db = cascade_peak_db(&bass.gains_db, 48_000.0);
    let (control, mut processor) = configured(48_000.0, enabled(bass.gains_db, 0.0));
    let mut loudest = 0.0f32;
    for start in (0..48_000).step_by(BLOCK) {
        let mut block = sine(start, BLOCK, 33.0, 48_000.0, 1.0);
        processor.process(&mut block);
        loudest = block.iter().fold(loudest, |peak, x| peak.max(x.abs()));
    }
    let reduction = control.take_gain_reduction_db();
    assert!(loudest <= 1.0 && loudest > 0.99, "peak {loudest}");
    assert!(
        // The filters' start-up transient may pass the sine peak by a hair.
        reduction > 5.0 && reduction <= peak_db + 0.01,
        "took {reduction:.3} dB, the fixed cut was {peak_db:.3} dB"
    );
    assert_eq!(control.take_gain_reduction_db(), 0.0, "taken once");
}

// covers: S26
#[test]
fn at_384_khz_a_falling_bass_peak_plays_at_the_gain_its_window_asks_for() {
    let rate = 384_000.0;
    let bass = preset("bassBoost").unwrap();
    let span = lookahead(rate);
    // A falling half-cycle raises the target for more than the 768-frame
    // window, so the minimum queue holds its most entries.
    let run = |scale: f64| {
        let (_c, mut processor) = configured(rate, enabled(bass.gains_db, 0.0));
        let input: Vec<f32> = (0..2 * 384_000)
            .flat_map(|n| {
                let t = f64::from(n) / rate;
                let x = (scale * (0.8 - 0.1 * t) * (2.0 * PI * 50.0 * t).sin()) as f32;
                [x, x]
            })
            .collect();
        let mut left = Vec::new();
        for chunk in input.chunks(2 * BLOCK) {
            let mut block = chunk.to_vec();
            processor.process(&mut block);
            left.extend(block.iter().step_by(2).map(|&x| f64::from(x)));
        }
        left
    };
    let limited = run(1.0);
    // 60 dB down nothing is limited: the bands alone, delayed.
    let bands: Vec<f64> = run(0.001).iter().map(|x| x * 1000.0).collect();
    // The gain S26 describes, worked out the long way.
    let release = 1.0 - (-1.0 / (0.150 * rate)).exp();
    let targets: Vec<f64> = bands[span..]
        .iter()
        .map(|y| if y.abs() > 1.0 { 1.0 / y.abs() } else { 1.0 })
        .collect();
    let (mut held, mut helds) = (1.0f64, Vec::new());
    let mut worst = 0.0f64;
    for frame in 0..targets.len() {
        let hold = targets[frame.saturating_sub(span)..=frame]
            .iter()
            .fold(1.0f64, |low, &t| low.min(t));
        held = if hold <= held || hold - held < 1e-6 {
            hold
        } else {
            held + (hold - held) * release
        };
        helds.push(held);
        if frame >= span {
            let recent = &helds[frame + 1 - span..=frame];
            let gain = recent.iter().sum::<f64>() / span as f64;
            let expected = (bands[frame] * gain).clamp(-1.0, 1.0);
            worst = worst.max((limited[frame] - expected).abs());
        }
    }
    assert!(worst < 1e-4, "off the expected gain by {worst}");
}

// covers: S26
#[test]
fn below_full_scale_the_limiter_gain_is_exactly_one_again_after_a_peak() {
    let (_c, mut processor) = configured(48_000.0, enabled([0.0; BAND_COUNT], 6.0));
    let held = lookahead(48_000.0);
    let mut burst = sine(0, BLOCK, 997.0, 48_000.0, 0.9);
    processor.process(&mut burst);
    // At 0.4, 1.9 dB under full scale with the +6 dB preamp; the release is
    // over within about 2 s.
    let mut output = Vec::new();
    for start in (0..144_000).step_by(BLOCK) {
        let mut block = sine(start, BLOCK, 997.0, 48_000.0, 0.4);
        processor.process(&mut block);
        output.extend_from_slice(&block);
    }
    let gain = 10f64.powf(6.0 / 20.0);
    let expected: Vec<f32> = sine(0, 144_000, 997.0, 48_000.0, 0.4)
        .iter()
        .map(|&x| (f64::from(x) * gain) as f32)
        .collect();
    let (tail, end) = (2 * 120_000, 2 * 140_000);
    assert_eq!(output[tail..end], expected[tail - 2 * held..end - 2 * held]);
}

// covers: S25, S26
#[test]
fn flat_stays_bit_transparent_and_as_late_as_with_the_eq_off() {
    let (mut control, mut processor) = configured(48_000.0, enabled([0.0; BAND_COUNT], 0.0));
    let held = lookahead(48_000.0);
    let input = sine(0, 16 * BLOCK, 997.0, 48_000.0, 0.9);
    let mut output = Vec::new();
    for (index, chunk) in input.chunks(2 * BLOCK).enumerate() {
        if index == 8 {
            control.set_settings(EqSettings {
                enabled: false,
                ..control.settings()
            });
        }
        let mut block = chunk.to_vec();
        processor.process(&mut block);
        output.extend_from_slice(&block);
    }
    assert!(output[..2 * held].iter().all(|&x| x == 0.0));
    assert_eq!(output[2 * held..], input[..input.len() - 2 * held]);
}

// covers: S26, S71
#[test]
fn at_master_100_a_mid_tone_is_as_loud_with_the_eq_on_as_with_it_off() {
    let curve = [5.0, 4.0, 1.0, 0.0, -2.0, 1.0, 0.0, 1.0, 4.0, 5.0];
    let master_db = 20.0 * gain_for_position(100.0).log10();
    let (_on_c, mut on) = configured(48_000.0, enabled(curve, 0.5));
    let mut off_settings = enabled(curve, 0.5);
    off_settings.enabled = false;
    let (_off_c, mut off) = configured(48_000.0, off_settings);
    let on_db = measure_db(&mut on, 48_000.0, 1000.0, 0.25) + master_db;
    let off_db = measure_db(&mut off, 48_000.0, 1000.0, 0.25) + master_db;
    // The curve itself and the preamp add 1.2 dB at 1 kHz; only a loss counts.
    assert!(
        on_db >= off_db - 1.0,
        "EQ on {on_db:.2} dB, EQ off {off_db:.2} dB"
    );
}

// covers: S26, S33
#[test]
fn the_user_preamp_plays_as_set_with_no_fixed_cut() {
    let bass = preset("bassBoost").unwrap();
    let peak = cascade_peak_db(&bass.gains_db, 48_000.0);
    let grid = grid_peak_db(&bass.gains_db, 48_000.0);
    assert!(
        grid > 0.0 && peak >= grid && peak - grid < 0.05,
        "Bass Boost peaks at {peak:.3} dB, {grid:.3} dB on the grid"
    );
    let (control, mut processor) = configured(48_000.0, enabled(bass.gains_db, -6.0));
    assert_eq!(
        control.settings().preamp_db,
        -6.0,
        "the user's preamp is kept"
    );
    let at_1k: f64 = design_bands(&bass.gains_db, 48_000.0)
        .iter()
        .map(|b| response_db(b, 1000.0, 48_000.0))
        .sum();
    let measured = measure_db(&mut processor, 48_000.0, 1000.0, 0.25);
    let expected = -6.0 + at_1k;
    assert!(
        (measured - expected).abs() < 0.05,
        "measured {measured:.3} dB, expected {expected:.3} dB"
    );
}

// covers: S27, S28
#[test]
fn toggling_bass_boost_on_a_steady_tone_never_steps_further_than_the_tone() {
    let gains = preset("bassBoost").unwrap().gains_db;
    let on = enabled(gains, -cascade_peak_db(&gains, 48_000.0));
    let off = EqSettings {
        enabled: false,
        ..on
    };
    let (mut control, mut processor) = configured(48_000.0, off);
    let input = sine(0, 40 * BLOCK, 33.0, 48_000.0, 0.5);
    let mut output = Vec::with_capacity(input.len());
    for (index, chunk) in input.chunks(2 * BLOCK).enumerate() {
        match index {
            10 => control.set_settings(on),
            25 => control.set_settings(off),
            _ => {}
        }
        let mut block = chunk.to_vec();
        processor.process(&mut block);
        output.extend_from_slice(&block);
    }
    // Bass Boost is unity at 33 Hz under that preamp, so the equalized tone's
    // steps equal the dry tone's up to one float32 rounding.
    let tone = largest_step(&input) + f32::EPSILON;
    let worst = largest_step(&output);
    assert!(worst <= tone, "step {worst} against the tone's {tone}");
    let (last, held) = (input.len() - 2 * BLOCK, 2 * lookahead(48_000.0));
    assert_eq!(
        output[last..],
        input[last - held..input.len() - held],
        "bypassed once the ramp is over"
    );
}

// covers: S27, S28
#[test]
fn turning_off_again_within_the_on_ramp_turns_back_smoothly_and_ends_dry() {
    const SHORT: usize = 128;
    let gains = preset("bassBoost").unwrap().gains_db;
    let on = enabled(gains, -cascade_peak_db(&gains, 48_000.0));
    let off = EqSettings {
        enabled: false,
        ..on
    };
    let (mut control, mut processor) = configured(48_000.0, off);
    let input = sine(0, 40 * SHORT, 33.0, 48_000.0, 0.5);
    let mut output = Vec::with_capacity(input.len());
    for (index, chunk) in input.chunks(2 * SHORT).enumerate() {
        // Off again 256 frames after on, before the 480-frame ramp is through.
        match index {
            10 => control.set_settings(on),
            12 => control.set_settings(off),
            _ => {}
        }
        let mut block = chunk.to_vec();
        processor.process(&mut block);
        output.extend_from_slice(&block);
    }
    let tone = largest_step(&input) + f32::EPSILON;
    let worst = largest_step(&output);
    assert!(worst <= tone, "step {worst} against the tone's {tone}");
    let (last, held) = (input.len() - 2 * SHORT, 2 * lookahead(48_000.0));
    assert_eq!(
        output[last..],
        input[last - held..input.len() - held],
        "the ramp ends dry"
    );
}

proptest! {
    // covers: S123, S125
    #[test]
    fn output_is_always_finite_and_within_full_scale(
        gains in proptest::array::uniform10(-12.0f64..=12.0),
        preamp in -12.0f64..=12.0,
        samples in proptest::collection::vec(
            prop_oneof![
                8 => -1.0f32..=1.0,
                1 => Just(f32::NAN),
                1 => Just(f32::INFINITY),
                1 => Just(f32::NEG_INFINITY),
                1 => -1e30f32..=1e30,
            ],
            2..2048,
        ),
    ) {
        let (_c, mut processor) = configured(48_000.0, enabled(gains, preamp));
        let mut block = samples;
        processor.process(&mut block);
        let frames = block.len() / 2 * 2;
        prop_assert!(block[..frames].iter().all(|x| x.is_finite() && x.abs() <= 1.0));
    }
}
