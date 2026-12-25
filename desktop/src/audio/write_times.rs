//! Runner-only measurement (`.github/workflows/o1-b3-sweep.yml`): how long
//! after AudioSync writes the default output's volume its own reading and its
//! own change notice give the new level, through the platform's [`Driver`].
//! Half of the writes come with every core busy.
//!
//! It moves the default output's volume: run it only on a CI runner.

use std::hint::black_box;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use audiosync_core::policy::system_volume::Lower;

use super::controller::Driver;

/// Writes with the machine idle, and as many with it busy.
const HALF: usize = 100;
/// How long a write is waited for.
const LIMIT: Duration = Duration::from_secs(5);

/// The thread the driver's change notice wakes, as it wakes the app's UI loop.
static WAITING: OnceLock<Thread> = OnceLock::new();

fn wake() {
    if let Some(waiting) = WAITING.get() {
        waiting.unpark();
    }
}

#[cfg(target_os = "linux")]
fn driver() -> impl Driver {
    super::pipewire::on_volume_change(wake);
    super::pipewire::test_driver().expect("the PipeWire driver starts")
}

#[cfg(windows)]
fn driver() -> impl Driver {
    super::wasapi::on_volume_change(wake);
    super::wasapi::WasapiDriver::new().expect("the Windows driver starts")
}

/// The machine's idle and whole processor time so far.
#[cfg(target_os = "linux")]
fn processor_time() -> (u64, u64) {
    let stat = std::fs::read_to_string("/proc/stat").expect("/proc/stat reads");
    let first = stat.lines().next().unwrap_or_default();
    let times: Vec<u64> = first
        .split_whitespace()
        .skip(1)
        .filter_map(|time| time.parse().ok())
        .collect();
    (times[3] + times[4], times.iter().sum())
}

#[cfg(windows)]
fn processor_time() -> (u64, u64) {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::GetSystemTimes;

    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: three live out pointers.
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }
        .expect("the processor times read");
    let ticks =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    // The kernel's time holds the idle time.
    (ticks(idle), ticks(kernel) + ticks(user))
}

/// One write, in milliseconds from its call.
struct Timed {
    lowered: bool,
    returned: f64,
    /// The first reading that gives the new level.
    read: Option<f64>,
    /// The first such reading with the change notice in.
    heard: Option<f64>,
    /// Readings that gave neither the old level nor the new.
    strays: u32,
}

/// Lowers the output `id` as the fold does for an odd `n`, else sets a level.
fn timed_write(driver: &mut impl Driver, id: &str, n: usize) -> Timed {
    let before = driver.master_reading(id).expect("its level reads").level;
    driver.endpoint_volume_changes();
    let lowered = n % 2 == 1;
    let target = before.db - 12.0 - (n / 2 % 10) as f64;
    let position = 0.70 + 0.05 * (n / 2 % 6) as f32;
    let reads_as = f64::from(driver.level_reads_back(position).unwrap_or(position));

    let start = Instant::now();
    let since = || start.elapsed().as_secs_f64() * 1000.0;
    let written = if lowered {
        driver
            .lower_endpoint(id, Lower::To(target), before)
            .map(|_| ())
    } else {
        driver.set_endpoint_level(id, position)
    };
    let mut timed = Timed {
        lowered,
        returned: since(),
        read: None,
        heard: None,
        strays: 0,
    };
    if let Err(error) = written {
        println!("ERROR write {n}: {error:?}");
    }
    let mut noticed = false;
    while start.elapsed() < LIMIT {
        noticed |= driver
            .endpoint_volume_changes()
            .iter()
            .any(|change| change.id == id);
        if let Ok(reading) = driver.master_reading(id) {
            let level = reading.level;
            let new = if lowered {
                level.db <= target + 0.01
            } else {
                (level.position - reads_as).abs() < 0.005
            };
            if new {
                timed.read = timed.read.or(Some(since()));
                if noticed {
                    timed.heard = Some(since());
                    break;
                }
            } else if level != before {
                timed.strays += 1;
            }
        }
        thread::park_timeout(Duration::from_millis(1));
    }
    timed
}

fn report(name: &str, times: &[Option<f64>]) {
    let mut shown: Vec<f64> = times.iter().copied().flatten().collect();
    shown.sort_by(f64::total_cmp);
    let share = |share: f64| {
        let nth = ((shown.len() as f64 * share).ceil() as usize).max(1);
        shown.get(nth - 1).copied().unwrap_or(f64::NAN)
    };
    println!(
        "RESULT {name}: writes={} median_ms={:.2} p95_ms={:.2} longest_ms={:.2} at_500_or_more={} never_in_5_s={}",
        times.len(),
        share(0.5),
        share(0.95),
        share(1.0),
        shown.iter().filter(|time| **time >= 500.0).count(),
        times.len() - shown.len(),
    );
}

#[test]
#[ignore = "moves the default output's volume: CI runner only"]
fn how_long_a_written_volume_takes_to_show() {
    assert!(
        std::env::var_os("GITHUB_ACTIONS").is_some(),
        "runs on a CI runner only"
    );
    let _ = WAITING.set(thread::current());
    let mut driver = driver();
    thread::sleep(Duration::from_secs(1));
    let outputs = driver.outputs().expect("the outputs are listed").endpoints;
    for output in &outputs {
        println!("LISTED {} default={}", output.id, output.is_default);
    }
    let output = outputs
        .into_iter()
        .min_by_key(|output| !output.is_default)
        .expect("an output");
    let id = output.id.clone();
    driver
        .watch_endpoint_volume(&id)
        .expect("its volume is followed");
    println!(
        "OUTPUT {:?} id={id} port={:?} level={:?} sessions={:?}",
        output.name,
        driver.output_port(&output),
        driver.master_reading(&id).map(|reading| reading.level),
        driver.session_pids(),
    );
    driver
        .set_endpoint_level(&id, 0.5)
        .expect("a first level is set");
    thread::sleep(Duration::from_secs(1));

    let cores = thread::available_parallelism().map_or(1, usize::from);
    let mut rows = String::from("half,n,kind,returned_ms,read_ms,heard_ms,strays\n");
    let mut all = Vec::new();
    for (half, spinners) in [("idle", 0), ("busy", cores)] {
        let spinning = Arc::new(AtomicBool::new(true));
        let threads: Vec<_> = (0..spinners)
            .map(|_| {
                let spinning = Arc::clone(&spinning);
                thread::spawn(move || {
                    let mut count = 0_u64;
                    while spinning.load(Ordering::Relaxed) {
                        count = black_box(count.wrapping_add(1));
                    }
                })
            })
            .collect();
        thread::sleep(Duration::from_secs(2));
        let began = processor_time();
        let mut timed = Vec::new();
        for n in 0..HALF {
            timed.push(timed_write(&mut driver, &id, n));
            thread::sleep(Duration::from_millis(100 + (n as u64 * 37) % 100));
        }
        let ended = processor_time();
        spinning.store(false, Ordering::Relaxed);
        for thread in threads {
            thread.join().expect("a spinner ends");
        }
        let idle = (ended.0 - began.0) as f64 / (ended.1 - began.1) as f64;
        println!(
            "HALF {half}: cores={cores} spinners={spinners} processor_busy={:.0}% strays={}",
            100.0 * (1.0 - idle),
            timed.iter().map(|write| write.strays).sum::<u32>(),
        );
        for (n, write) in timed.iter().enumerate() {
            let ms = |time: Option<f64>| time.map_or(String::new(), |time| format!("{time:.3}"));
            rows += &format!(
                "{half},{n},{},{:.3},{},{},{}\n",
                if write.lowered { "lower" } else { "set" },
                write.returned,
                ms(write.read),
                ms(write.heard),
                write.strays,
            );
        }
        let read: Vec<_> = timed.iter().map(|write| write.read).collect();
        let heard: Vec<_> = timed.iter().map(|write| write.heard).collect();
        let returned: Vec<_> = timed.iter().map(|write| Some(write.returned)).collect();
        report(&format!("{half} read"), &read);
        report(&format!("{half} notice"), &heard);
        report(&format!("{half} call returned"), &returned);
        all.extend(timed);
    }
    let read: Vec<_> = all.iter().map(|write| write.read).collect();
    let heard: Vec<_> = all.iter().map(|write| write.heard).collect();
    report("all read", &read);
    report("all notice", &heard);
    if let Some(path) = std::env::var_os("WRITE_TIMES_OUT") {
        std::fs::write(path, rows).expect("the rows are written");
    }
}
