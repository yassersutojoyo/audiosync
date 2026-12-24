//! Offline rig for the equalizer's peak limiter (S26): synthetic programme
//! through his curve, EQ on against EQ off and against the fixed cut it
//! replaced. `cargo test --test eq_limiter_rig -- --nocapture` prints the
//! figures.

use std::f64::consts::TAU;

use audiosync_core::eq::{EqSettings, cascade_peak_db, equalizer, lookahead_frames};

const RATE: f64 = 48_000.0;
const SECONDS: usize = 12;
const BLOCK: usize = 512;
/// The gain trace is read in 1 ms windows.
const WINDOW: usize = 48;
const CURVE: [f64; 10] = [5.0, 4.0, 1.0, 0.0, -2.0, 1.0, 0.0, 1.0, 4.0, 5.0];
const PREAMP_DB: f64 = 0.5;

/// A small deterministic noise source (xorshift), in -1 to 1.
struct Noise(u64);

impl Noise {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }
}

/// A decaying hit that starts every `period` seconds, `offset` in.
fn hit(t: f64, period: f64, offset: f64, decay: f64) -> f64 {
    let since = (t - offset).rem_euclid(period);
    (-since / decay).exp()
}

/// Mono programme normalized to a full-scale peak.
fn normalized(mut signal: Vec<f64>) -> Vec<f64> {
    let peak = signal.iter().fold(0.0f64, |p, x| p.max(x.abs()));
    for x in &mut signal {
        *x /= peak;
    }
    signal
}

/// (a) A dynamic mix: kick, snare, hats and a held chord that swells and
/// falls, with a quieter middle section, lightly soft-clipped.
fn dynamic() -> Vec<f64> {
    let mut noise = Noise(0x9E37_79B9_7F4A_7C15);
    normalized(
        (0..SECONDS * RATE as usize)
            .map(|i| {
                let t = i as f64 / RATE;
                let section = if (4.0..8.0).contains(&t) { 0.8 } else { 1.0 };
                let kick = 0.7 * hit(t, 0.5, 0.0, 0.09) * (TAU * 55.0 * t).sin();
                let snare = hit(t, 1.0, 0.5, 0.05) * noise.next();
                let hats = 0.15 * hit(t, 0.125, 0.0, 0.015) * noise.next();
                let swell = 0.55 + 0.45 * (TAU * 0.25 * t).sin();
                let chord: f64 = [
                    (220.0, 0.0),
                    (330.0, 1.1),
                    (440.0, 2.3),
                    (660.0, 0.7),
                    (1320.0, 3.9),
                    (2640.0, 5.2),
                ]
                .iter()
                .map(|(f, phase)| (TAU * f * t + phase).sin())
                .sum::<f64>()
                    / 6.0;
                section * (0.8 * (0.55 * kick + 0.25 * snare + hats + swell * chord)).tanh()
            })
            .collect(),
    )
}

/// (b) A loud, bass-heavy master: kick and a held bass line pushed into a
/// soft clipper, so the peaks sit close to the body.
fn loud_master() -> Vec<f64> {
    let mut noise = Noise(0xD1B5_4A32_D192_ED03);
    normalized(
        (0..SECONDS * RATE as usize)
            .map(|i| {
                let t = i as f64 / RATE;
                let kick = hit(t, 0.5, 0.0, 0.12) * (TAU * 50.0 * t).sin();
                let note = [55.0, 55.0, 65.4, 73.4][(t / 1.0) as usize % 4];
                let bass = (TAU * note * t).sin();
                let mids = [440.0, 660.0, 990.0]
                    .iter()
                    .map(|f| (TAU * f * t).sin())
                    .sum::<f64>()
                    / 3.0;
                let mix = kick + 0.5 * bass + 0.35 * mids + 0.1 * noise.next();
                (0.9 * mix).tanh()
            })
            .collect(),
    )
}

fn crest_db(signal: &[f64]) -> f64 {
    let peak = signal.iter().fold(0.0f64, |p, x| p.max(x.abs()));
    let rms = (signal.iter().map(|x| x * x).sum::<f64>() / signal.len() as f64).sqrt();
    20.0 * (peak / rms).log10()
}

/// Left channel of `signal` (copied to both) after the equalizer with
/// `settings`, and the deepest reduction the control half reported.
fn run(signal: &[f64], settings: EqSettings) -> (Vec<f64>, f64) {
    let (mut control, mut processor) = equalizer();
    assert!(control.set_sample_rate(RATE));
    control.set_settings(settings);
    processor.process(&mut vec![0.0f32; 2 * 4096]);
    control.take_gain_reduction_db();
    let mut out = Vec::with_capacity(signal.len());
    for chunk in signal.chunks(BLOCK) {
        let mut block: Vec<f32> = chunk.iter().flat_map(|&x| [x as f32; 2]).collect();
        processor.process(&mut block);
        out.extend(block.iter().step_by(2).map(|&x| f64::from(x)));
    }
    (out, control.take_gain_reduction_db())
}

/// RBJ cookbook second-order section, for the band measurement only.
struct Section {
    b: [f64; 3],
    a: [f64; 2],
}

impl Section {
    fn pass(high: bool, f: f64) -> Section {
        let w = TAU * f / RATE;
        let alpha = w.sin() / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
        let c = w.cos();
        let a0 = 1.0 + alpha;
        let b = if high {
            [(1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0]
        } else {
            [(1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0]
        };
        Section {
            b: b.map(|v| v / a0),
            a: [-2.0 * c / a0, (1.0 - alpha) / a0],
        }
    }

    fn filter(&self, x: &[f64]) -> Vec<f64> {
        let (mut z1, mut z2) = (0.0, 0.0);
        x.iter()
            .map(|&v| {
                let y = self.b[0] * v + z1;
                z1 = self.b[1] * v - self.a[0] * y + z2;
                z2 = self.b[2] * v - self.a[1] * y;
                y
            })
            .collect()
    }
}

/// Level in dB of `x` between 250 Hz and 3 kHz (two 12 dB/octave sections
/// each side), skipping the first second.
fn mids_db(x: &[f64]) -> f64 {
    let mut y = x.to_vec();
    for section in [
        Section::pass(true, 250.0),
        Section::pass(true, 250.0),
        Section::pass(false, 3000.0),
        Section::pass(false, 3000.0),
    ] {
        y = section.filter(&y);
    }
    let settled = &y[RATE as usize..];
    10.0 * (settled.iter().map(|v| v * v).sum::<f64>() / settled.len() as f64).log10()
}

/// Gain reduction in dB per 1 ms window: limited output against the same
/// curve run 20 dB down (never limited) and scaled back up.
fn reduction_trace(limited: &[f64], linear: &[f64]) -> Vec<f64> {
    limited
        .chunks(WINDOW)
        .zip(linear.chunks(WINDOW))
        .map(|(on, lin)| {
            let e_on: f64 = on.iter().map(|v| v * v).sum();
            let e_lin: f64 = lin.iter().map(|v| v * v).sum();
            if e_lin < 1e-12 {
                0.0
            } else {
                (-10.0 * (e_on / e_lin).log10()).max(0.0)
            }
        })
        .collect()
}

fn moving_average(x: &[f64], span: usize) -> Vec<f64> {
    let mut sum = 0.0;
    let mut out = Vec::with_capacity(x.len());
    for (i, v) in x.iter().enumerate() {
        sum += v;
        if i >= span {
            sum -= x[i - span];
        }
        out.push(sum / span.min(i + 1) as f64);
    }
    out
}

/// RMS of the gain trace between about 1 and 10 Hz, in dB: the trace
/// smoothed over 50 ms (cuts above 10 Hz) minus it smoothed over 500 ms
/// (cuts below 1 Hz).
fn pumping_db(trace: &[f64]) -> f64 {
    let fast = moving_average(trace, 50);
    let slow = moving_average(trace, 500);
    let band: Vec<f64> = fast
        .iter()
        .zip(&slow)
        .skip(1000)
        .map(|(f, s)| f - s)
        .collect();
    (band.iter().map(|v| v * v).sum::<f64>() / band.len() as f64).sqrt()
}

struct Figures {
    crest: f64,
    max_reduction: f64,
    median_engaged: f64,
    engaged_share: f64,
    mids_vs_off: f64,
    mids_vs_fixed_cut: f64,
    worst_window_vs_fixed_cut: f64,
    pumping: f64,
}

fn measure(signal: &[f64]) -> Figures {
    let on = EqSettings {
        enabled: true,
        preamp_db: PREAMP_DB,
        gains_db: CURVE,
    };
    let peak = cascade_peak_db(&CURVE, RATE).max(0.0);
    let (limited, max_reduction) = run(signal, on);
    let quiet: Vec<f64> = signal.iter().map(|x| x * 0.1).collect();
    let linear: Vec<f64> = run(&quiet, on).0.iter().map(|x| x * 10.0).collect();
    let (off, _) = run(
        signal,
        EqSettings {
            enabled: false,
            ..on
        },
    );
    let fixed_cut: Vec<f64> = linear
        .iter()
        .map(|x| (x * 10f64.powf(-peak / 20.0)).clamp(-1.0, 1.0))
        .collect();
    let trace = reduction_trace(&limited, &linear);
    let mut engaged: Vec<f64> = trace.iter().copied().filter(|&r| r > 0.01).collect();
    engaged.sort_by(f64::total_cmp);
    let cut_trace = reduction_trace(&fixed_cut, &linear);
    let worst = trace
        .iter()
        .zip(&cut_trace)
        .map(|(new, old)| old - new)
        .fold(f64::INFINITY, f64::min);
    Figures {
        crest: crest_db(signal),
        max_reduction,
        median_engaged: engaged.get(engaged.len() / 2).copied().unwrap_or(0.0),
        engaged_share: engaged.len() as f64 / trace.len() as f64,
        mids_vs_off: mids_db(&limited) - mids_db(&off),
        mids_vs_fixed_cut: mids_db(&limited) - mids_db(&fixed_cut),
        worst_window_vs_fixed_cut: worst,
        pumping: pumping_db(&trace),
    }
}

fn report(name: &str, f: &Figures) {
    println!(
        "{name}: crest {:.1} dB; gain reduction max {:.2} dB, median while engaged {:.2} dB, \
         engaged {:.1}% of the time; mids 250 Hz-3 kHz {:+.2} dB against EQ off, {:+.2} dB \
         against the fixed cut (worst 1 ms window {:+.2} dB); 1-10 Hz gain ripple {:.3} dB RMS",
        f.crest,
        f.max_reduction,
        f.median_engaged,
        100.0 * f.engaged_share,
        f.mids_vs_off,
        f.mids_vs_fixed_cut,
        f.worst_window_vs_fixed_cut,
        f.pumping,
    );
}

// covers: S26
#[test]
fn a_dynamic_programme_keeps_its_mids_within_1_db_of_the_eq_off() {
    let figures = measure(&dynamic());
    report("(a) dynamic", &figures);
    assert!(
        (11.0..15.0).contains(&figures.crest),
        "crest {}",
        figures.crest
    );
    assert!(figures.mids_vs_off.abs() <= 1.0, "{}", figures.mids_vs_off);
    assert_eq!(lookahead_frames(RATE), 96);
}

// covers: S26
#[test]
fn a_loud_bass_heavy_master_is_never_quieter_than_the_fixed_cut() {
    let figures = measure(&loud_master());
    report("(b) loud master", &figures);
    assert!(
        (6.0..10.0).contains(&figures.crest),
        "crest {}",
        figures.crest
    );
    assert!(
        figures.mids_vs_fixed_cut >= 0.0,
        "{}",
        figures.mids_vs_fixed_cut
    );
    assert!(
        figures.worst_window_vs_fixed_cut >= -0.01,
        "{}",
        figures.worst_window_vs_fixed_cut
    );
}
