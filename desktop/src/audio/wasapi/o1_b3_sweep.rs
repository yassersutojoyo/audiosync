//! Runner-only measurement (`.github/workflows/o1-b3-sweep.yml`): the whole
//! system captured through the real `start` and mix loop, endpoint loopback
//! with the S480 volume undo, while the default output's software volume is
//! swept and stepped the way the volume keys step it. Prints the captured
//! level per 10 ms block against the steady level at full volume, which it may
//! pass by 1 dB at most and fall under by no more than the volume moved in the
//! 150 ms before, plus 1 dB.
//!
//! It plays a 1 kHz tone at -12 dBFS on the default output and moves that
//! output's volume: run it only on a CI runner, never on a machine in use.

use std::f64::consts::TAU;
use std::io::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use audiosync_core::eq::equalizer;
use audiosync_core::reader::Reader;
use audiosync_core::ring::Ring;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient,
    IAudioRenderClient, WAVEFORMATEX, eConsole, eRender,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::HSTRING;

use super::super::com::Apartment;
use super::super::devices::{device_id, enumerator};
use super::start;
use crate::audio::SESSION_RATE;
use crate::audio::capture::{Activation, CaptureTarget, Feeds, LoopbackMode, SystemRoute};
use crate::audio::controller::CaptureHandle;

const BLOCK: usize = SESSION_RATE as usize / 100;
const TONE_PEAK: f64 = 0.25;
/// How far behind the newest frame the reader reads, 200 ms.
const READ_DELAY: i64 = SESSION_RATE as i64 / 5;
/// How long a volume change may still be heard, in seconds.
const TRAIL: f64 = 0.15;
/// How far past either side a block may lie, in dB.
const SLACK_DB: f64 = 1.0;

fn db(value: f64) -> f64 {
    20.0 * value.max(1e-9).log10()
}

fn play(playing: &AtomicBool) {
    let _com = Apartment::enter().expect("COM");
    // SAFETY: calls on the default render endpoint's shared stream, owned by
    // this thread; GetBuffer hands out `frames` stereo float frames until
    // ReleaseBuffer.
    unsafe {
        let client: IAudioClient = enumerator()
            .expect("enumerator")
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .expect("default output")
            .Activate(CLSCTX_ALL, None)
            .expect("IAudioClient");
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
            nChannels: 2,
            nSamplesPerSec: SESSION_RATE,
            nAvgBytesPerSec: SESSION_RATE * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                1_000_000,
                0,
                &format,
                None,
            )
            .expect("Initialize render");
        let event = CreateEventW(None, false, false, None).expect("event");
        client.SetEventHandle(event).expect("SetEventHandle");
        let render: IAudioRenderClient = client.GetService().expect("render client");
        let size = client.GetBufferSize().expect("buffer size");
        let mut phase = 0.0f64;
        let mut started = false;
        while playing.load(Ordering::Relaxed) {
            let frames = size.saturating_sub(client.GetCurrentPadding().expect("padding"));
            if frames > 0 {
                let data = render.GetBuffer(frames).expect("GetBuffer");
                let samples =
                    std::slice::from_raw_parts_mut(data.cast::<f32>(), frames as usize * 2);
                for frame in samples.as_chunks_mut::<2>().0 {
                    frame.fill((TONE_PEAK * phase.sin()) as f32);
                    phase = (phase + TAU * 1_000.0 / f64::from(SESSION_RATE)) % TAU;
                }
                render.ReleaseBuffer(frames, 0).expect("ReleaseBuffer");
            }
            if !started {
                client.Start().expect("Start render");
                started = true;
            }
            WaitForSingleObject(event, 200);
        }
        let _ = client.Stop();
    }
}

/// How far, in dB, the volume moved from [`TRAIL`] before the block whose first
/// frame is at `t` to its last frame, 10 ms on; `levels` holds when each level
/// was set, oldest first.
fn moved(levels: &[(f64, f64)], t: f64) -> f64 {
    let from = levels
        .iter()
        .rposition(|level| level.0 <= t - TRAIL)
        .unwrap_or(0);
    let heard = levels[from..]
        .iter()
        .take_while(|level| level.0 <= t + 0.01);
    let (low, high) = heard.fold((f64::MAX, f64::MIN), |(low, high), level| {
        (low.min(level.1), high.max(level.1))
    });
    (high - low).max(0.0)
}

/// The volume script: (seconds from the start, scalar, phase name).
fn script() -> Vec<(f64, f32, &'static str)> {
    let mut steps = vec![(0.0, 1.0, "hold-1.0")];
    let mut t = 2.5;
    steps.push((t, 0.1, "jump-0.1"));
    t += 1.5;
    for i in 1..=90 {
        steps.push((t, 0.1 + 0.01 * i as f32, "sweep-up"));
        t += 0.02;
    }
    t += 1.0;
    for i in 1..=90 {
        steps.push((t, 1.0 - 0.01 * i as f32, "sweep-down"));
        t += 0.02;
    }
    t += 1.0;
    steps.push((t, 0.5, "jump-0.5"));
    t += 1.0;
    for i in 1..=25 {
        steps.push((t, 0.5 + 0.02 * i as f32, "keys-up"));
        t += 0.033;
    }
    t += 1.0;
    for i in 1..=25 {
        steps.push((t, 1.0 - 0.02 * i as f32, "keys-down"));
        t += 0.033;
    }
    t += 1.0;
    for i in 0..20 {
        let up = i % 2 == 0;
        steps.push((t, if up { 0.52 } else { 0.5 }, "keys-alternate"));
        t += 0.05;
    }
    t += 1.0;
    for i in 1..=20 {
        steps.push((t, 0.5 - 0.02 * i as f32, "keys-down-low"));
        t += 0.033;
    }
    t += 1.0;
    for i in 1..=45 {
        steps.push((t, 0.1 + 0.02 * i as f32, "keys-up-from-0.1"));
        t += 0.033;
    }
    t += 1.5;
    steps.push((t, 1.0, "end"));
    steps
}

#[test]
#[ignore = "plays a tone and moves the default output's volume: CI runner only"]
fn o1_b3_volume_sweep_never_overshoots() {
    // `--ignored` on a PC would put its volume at 100% and play a tone.
    assert!(
        std::env::var_os("GITHUB_ACTIONS").is_some(),
        "runs on a CI runner only"
    );
    let _com = Apartment::enter().expect("COM");
    // SAFETY: calls on the default render endpoint and its volume control.
    let (endpoint, volume) = unsafe {
        let device = enumerator()
            .expect("enumerator")
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .expect("default output");
        let id = device_id(&device).expect("id");
        let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None).expect("volume");
        (id, volume)
    };
    // SAFETY: calls on the live volume control.
    unsafe {
        volume.SetMute(false, std::ptr::null()).expect("unmute");
        volume
            .SetMasterVolumeLevelScalar(1.0, std::ptr::null())
            .expect("volume 1.0");
        let hardware = volume.QueryHardwareSupport().expect("hardware support");
        let (min, max, step) = {
            let (mut min, mut max, mut step) = (0.0f32, 0.0f32, 0.0f32);
            volume
                .GetVolumeRange(&mut min, &mut max, &mut step)
                .expect("range");
            (min, max, step)
        };
        println!("ENDPOINT {endpoint} hardware_mask={hardware} range_db={min}..{max} step={step}");
        for scalar in [0.1f32, 0.2, 0.3, 0.5, 0.8, 1.0] {
            volume
                .SetMasterVolumeLevelScalar(scalar, std::ptr::null())
                .expect("scalar");
            println!(
                "TAPER scalar={scalar:.2} db={:.2}",
                volume.GetMasterVolumeLevel().expect("level")
            );
        }
    }
    let playing = Arc::new(AtomicBool::new(true));
    let player = {
        let playing = Arc::clone(&playing);
        thread::spawn(move || play(&playing))
    };
    let ring = Ring::for_rate(SESSION_RATE).expect("ring");
    let writer = ring.writer().expect("writer");
    let (_control, processor) = equalizer();
    let mut capture = start(
        CaptureTarget::Loopback(Activation {
            mode: LoopbackMode::ExcludeTree,
            target_pid: std::process::id(),
        }),
        writer,
        processor,
        Feeds::default(),
    )
    .expect("capture starts");
    capture.route(Some(&SystemRoute {
        endpoint: endpoint.clone(),
        apps: Vec::new(),
        players: None,
    }));
    thread::sleep(Duration::from_millis(1500));

    let script = script();
    let end = script.last().map_or(0.0, |s| s.0) + 0.5;
    let origin = Instant::now();
    let mover = {
        let script = script.clone();
        let endpoint = endpoint.clone();
        thread::spawn(move || {
            let _com = Apartment::enter().expect("COM");
            // SAFETY: activates the volume control of the endpoint measured.
            let shared_volume: IAudioEndpointVolume = unsafe {
                enumerator()
                    .expect("enumerator")
                    .GetDevice(&HSTRING::from(endpoint))
                    .expect("device")
                    .Activate(CLSCTX_ALL, None)
                    .expect("volume")
            };
            let mut levels = Vec::new();
            for (at, scalar, _) in script {
                let wait = Duration::from_secs_f64(at).saturating_sub(origin.elapsed());
                thread::sleep(wait);
                let set = origin.elapsed().as_secs_f64();
                // SAFETY: calls on the live volume control.
                let level = unsafe {
                    shared_volume
                        .SetMasterVolumeLevelScalar(scalar, std::ptr::null())
                        .expect("scalar");
                    shared_volume.GetMasterVolumeLevel().expect("level")
                };
                levels.push((set, f64::from(level)));
            }
            levels
        })
    };

    let mut reader = Reader::new(Arc::clone(&ring), SESSION_RATE);
    let mut out = vec![0.0f32; BLOCK * 2];
    let mut blocks: Vec<(f64, f64)> = Vec::new();
    let mut corrections = 0;
    let mut next: Option<i64> = None;
    while origin.elapsed().as_secs_f64() < end + 0.3 {
        if next.is_some_and(|next| (ring.frames_written() as i64) < next + READ_DELAY) {
            thread::sleep(Duration::from_millis(2));
            continue;
        }
        let report = reader.read(&mut out, BLOCK, READ_DELAY, SESSION_RATE as i64);
        if report.frames == 0 || report.copied == 0 {
            thread::sleep(Duration::from_millis(2));
            continue;
        }
        next = Some(report.start + report.frames as i64);
        if !matches!(report.correction, audiosync_core::reader::Correction::None) {
            corrections += 1;
        }
        let sum: f64 = out.iter().map(|s| f64::from(*s).powi(2)).sum();
        let rms = (sum / out.len() as f64).sqrt();
        // The block's first frame left the capture about READ_DELAY before it was read.
        let at = origin.elapsed().as_secs_f64() - READ_DELAY as f64 / f64::from(SESSION_RATE);
        blocks.push((at, db(rms)));
    }
    let levels = mover.join().expect("mover");
    playing.store(false, Ordering::Relaxed);
    player.join().expect("player");
    drop(capture);

    let phase_at = |t: f64| {
        script
            .iter()
            .rev()
            .find(|s| s.0 <= t)
            .map_or("before", |s| s.2)
    };
    let mut steady: Vec<f64> = blocks
        .iter()
        .filter(|b| (0.5..2.3).contains(&b.0))
        .map(|b| b.1)
        .collect();
    steady.sort_by(f64::total_cmp);
    assert!(!steady.is_empty(), "no steady blocks");
    let steady = steady[steady.len() / 2];
    let measured: Vec<&(f64, f64)> = blocks.iter().filter(|b| b.0 >= 0.5).collect();
    let worst = measured
        .iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .expect("blocks");
    let lowest = measured
        .iter()
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .expect("blocks");
    if let Ok(path) = std::env::var("O1_B3_OUT") {
        let mut file = std::fs::File::create(path).expect("csv");
        writeln!(file, "t_s,level_db,over_steady_db,phase").expect("csv");
        for (t, level) in &blocks {
            writeln!(
                file,
                "{t:.3},{level:.3},{:.3},{}",
                level - steady,
                phase_at(*t)
            )
            .expect("csv");
        }
    }
    let mut names: Vec<&str> = script.iter().map(|s| s.2).collect();
    names.dedup();
    for name in names {
        let levels: Vec<f64> = measured
            .iter()
            .filter(|b| phase_at(b.0) == name)
            .map(|b| b.1 - steady)
            .collect();
        if levels.is_empty() {
            continue;
        }
        let max = levels.iter().copied().fold(f64::MIN, f64::max);
        let min = levels.iter().copied().fold(f64::MAX, f64::min);
        println!(
            "PHASE {name} blocks={} max_over_db={max:.2} min_over_db={min:.2}",
            levels.len()
        );
    }
    let over = worst.1 - steady;
    println!(
        "RESULT steady_db={steady:.2} blocks={} corrections={corrections} worst_over_db={over:.2} at_s={:.2} phase={} lowest_under_db={:.2} at_s={:.2} phase={}",
        measured.len(),
        worst.0,
        phase_at(worst.0),
        lowest.1 - steady,
        lowest.0,
        phase_at(lowest.0)
    );
    let (dip_at, dip) = measured
        .iter()
        .map(|b| (b.0, steady - b.1 - moved(&levels, b.0)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .expect("blocks");
    println!(
        "RESULT worst_dip_past_the_move_db={dip:.2} at_s={dip_at:.2} phase={}",
        phase_at(dip_at)
    );
    let passed = over <= SLACK_DB && dip <= SLACK_DB;
    println!("{} O1-B3", if passed { "PASS" } else { "FAIL" });
    assert!(
        passed,
        "worst block {over:.2} dB over the steady level, worst dip {dip:.2} dB past the volume's move"
    );
}
