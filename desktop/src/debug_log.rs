//! The debug log, the Windows counterpart of the macOS app's
//! `AUDIOSYNC_DEBUG=1` log: a plain-text record of what the app did, for
//! whoever debugs it on a real PC.
//!
//! It is off unless the environment sets `AUDIOSYNC_DEBUG` to exactly `1`.
//! Then the app empties `audiosync-debug.log` in the temporary folder
//! (`%TEMP%\audiosync-debug.log`; on Linux `$XDG_STATE_HOME/audiosync/debug.log`)
//! at launch, after moving the last run's copy to `.prev.log`, and appends
//! one line per event, each starting with the time in UTC, to the millisecond
//! (`2026-10-18T17:52:13.456Z`), up to [`MAX_BYTES`]. While it is off, only
//! a panic's line ([`log_panics`]) is appended to that file.
//!
//! A message is built only while the log is on: [`DebugLog::log`] takes a
//! closure. The thread that logs never touches the file: lines go over a
//! channel to one writer thread, which appends them and flushes whenever the
//! channel runs empty, so the file stays complete when the app is killed.
//! The UI thread and the calibration estimate threads log; threads with no
//! handle on that log (the microphone's, power and single-copy notices, the
//! driver thread's one-time Pro Audio refusal at setup) append through one
//! of their own. The capture and render threads never log while streaming
//! (spec S131): the UI thread logs what they report, and reads the counters
//! they keep for a status line every few seconds.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The environment variable that turns the log on when it is `1`.
pub const ENV_VAR: &str = "AUDIOSYNC_DEBUG";

/// The log's file name, in the temporary folder.
pub const FILE_NAME: &str = "audiosync-debug.log";

/// The most the log grows to, so a PC that streams for days doesn't fill
/// its disk (the status line alone adds a few MB a day).
pub const MAX_BYTES: u64 = 50 * 1024 * 1024;

/// What the writer thread is asked to do.
enum Request {
    /// Append a message, logged at this time.
    Line(SystemTime, String),
    /// Flush the file, then answer.
    Flush(Sender<()>),
    /// Say so, then stall until released: a writer stuck on the file.
    #[cfg(test)]
    Hold(Sender<()>, Receiver<()>),
}

/// The debug log, or a log that writes nothing (the default). Clones write
/// to the same file, in the order they log.
#[derive(Clone, Default)]
pub struct DebugLog {
    writer: Option<Sender<Request>>,
}

impl DebugLog {
    /// The log the environment asks for when `AUDIOSYNC_DEBUG` is `1`,
    /// nothing otherwise: `audiosync-debug.log` in the temporary folder, or
    /// on Linux `debug.log` in the state folder (the temporary folder only
    /// when that can't be made, which the log's first line then says).
    /// A `relaunched` start keeps what the file holds (spec S309).
    pub fn from_env(relaunched: bool) -> DebugLog {
        let (path, warning) = env_path();
        let log = DebugLog::at_launch(path, relaunched);
        if let Some(warning) = warning {
            log.log(|| warning);
        }
        log
    }

    /// [`DebugLog::from_env`] that keeps what the file holds: for a second
    /// launch, which adds its line to the running copy's log.
    #[cfg_attr(
        not(any(windows, target_os = "linux")),
        expect(dead_code, reason = "only Windows and Linux hand over")
    )]
    pub fn appending_from_env() -> DebugLog {
        DebugLog::open(env_path().0, MAX_BYTES, false)
    }

    /// The launch log at `path`, the last run's kept as `.prev.log` and the
    /// log emptied, unless the old copy relaunched this one after an update,
    /// whose lines (the signature check among them) stay.
    fn at_launch(path: Option<PathBuf>, relaunched: bool) -> DebugLog {
        if relaunched {
            DebugLog::open(path, MAX_BYTES, false)
        } else {
            if let Some(path) = &path {
                keep_previous(path);
            }
            DebugLog::new(path)
        }
    }

    /// A log written to `path`, emptied first, or one that writes nothing
    /// for `None` and when the file can't be created.
    pub fn new(path: Option<PathBuf>) -> DebugLog {
        DebugLog::with_limit(path, MAX_BYTES)
    }

    /// [`DebugLog::new`] that stops growing at `max_bytes` instead of
    /// [`MAX_BYTES`].
    fn with_limit(path: Option<PathBuf>, max_bytes: u64) -> DebugLog {
        DebugLog::open(path, max_bytes, true)
    }

    /// A log written to `path`, emptied first when `empty` is set.
    fn open(path: Option<PathBuf>, max_bytes: u64, empty: bool) -> DebugLog {
        let Some(file) = path.and_then(|path| open_file(&path, empty)) else {
            return DebugLog::default();
        };
        // An append counts what the file already holds toward the limit.
        let written = if empty {
            0
        } else {
            file.metadata().map_or(max_bytes, |meta| meta.len())
        };
        let (writer, requests) = mpsc::channel();
        let started = thread::Builder::new()
            .name("audiosync-debug-log".to_owned())
            .spawn(move || write_requests(&requests, file, written, max_bytes));
        DebugLog {
            writer: started.ok().map(|_| writer),
        }
    }

    /// Whether lines reach a file.
    pub fn enabled(&self) -> bool {
        self.writer.is_some()
    }

    /// Appends the line `message` builds, stamped with the time now. While
    /// the log is off, `message` isn't called. Never waits for the file.
    pub fn log(&self, message: impl FnOnce() -> String) {
        if let Some(writer) = &self.writer {
            let time = SystemTime::now();
            let _ = writer.send(Request::Line(time, message()));
        }
    }

    /// Waits at most `timeout` for every line logged so far to reach the
    /// file, for the end of the app and for tests. Returns whether they did;
    /// always true for a log that writes nothing.
    pub fn flush(&self, timeout: Duration) -> bool {
        let Some(writer) = &self.writer else {
            return true;
        };
        let (done, answer) = mpsc::channel();
        writer.send(Request::Flush(done)).is_ok() && answer.recv_timeout(timeout).is_ok()
    }
}

/// Opens the log for appending, so every write lands at the end even if
/// something else truncates or writes the file meanwhile.
#[cfg(not(target_os = "linux"))]
fn open_file(path: &Path, empty: bool) -> Option<File> {
    if empty {
        File::create(path).ok()?;
    }
    OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(path)
        .ok()
}

/// Opens the log for appending, readable by this user only: it can hold a
/// live pairing code, and the `/tmp` fallback is shared by every user. A
/// symlink, a non-regular file, a hard-linked one or another user's file at
/// the path is refused.
#[cfg(target_os = "linux")]
fn open_file(path: &Path, empty: bool) -> Option<File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    // O_NONBLOCK keeps a FIFO at the path from blocking the open.
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .ok()?;
    let info = file.metadata().ok()?;
    // SAFETY: getuid has no preconditions and cannot fail.
    let me = unsafe { libc::getuid() };
    if !info.is_file() || info.uid() != me || info.nlink() != 1 {
        return None;
    }
    // An older log may have been readable by everyone.
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .ok()?;
    if empty {
        file.set_len(0).ok()?;
    }
    Some(file)
}

/// Moves the log at `path` to `.prev.log` in its folder, replacing an older
/// one (spec S489); when the move fails the log is emptied as before.
fn keep_previous(path: &Path) {
    let name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
    if let Some(stem) = name.strip_suffix(".log") {
        let _ = std::fs::rename(path, path.with_file_name(format!("{stem}.prev.log")));
    }
}

/// The log file name `base` for the user's copy, with `-<name>` before
/// `.log` for a test copy (`crate::test_instance`), so it never empties the
/// user's log.
pub fn file_name_for(base: &str, instance: Option<&str>) -> String {
    match (instance, base.strip_suffix(".log")) {
        (Some(name), Some(stem)) => format!("{stem}-{name}.log"),
        _ => base.to_owned(),
    }
}

/// Where the log goes for the value of `AUDIOSYNC_DEBUG`: [`FILE_NAME`]
/// ([`file_name_for`] in a test copy) in
/// `dir` when the value is exactly `1`, nowhere for any other value or none.
pub fn log_path(setting: Option<&OsStr>, dir: &Path) -> Option<PathBuf> {
    (setting == Some(OsStr::new("1")))
        .then(|| dir.join(file_name_for(FILE_NAME, crate::test_instance::current())))
}

/// The log's folder: the temporary folder, or in an MSIX install the
/// package's local cache folder, which goes with the package; the exe's
/// copy may have a log in the temporary folder that Windows would open in
/// place.
#[cfg(any(not(target_os = "linux"), test))]
fn log_dir(package: Option<&crate::package::Package>, temp: PathBuf) -> Option<PathBuf> {
    match package {
        Some(package) => package.local_cache.clone(),
        None => Some(temp),
    }
}

/// With `AUDIOSYNC_DEBUG=1`, set to `1` to keep auto-connect off for one
/// launch, so a debug run never switches on the household's speakers.
pub const NO_AUTO_CONNECT_VAR: &str = "AUDIOSYNC_NO_AUTO_CONNECT";

/// Whether a launch skips auto-connect, for the values of `AUDIOSYNC_DEBUG`
/// and [`NO_AUTO_CONNECT_VAR`]: only when both are exactly `1`.
pub fn skips_auto_connect(debug: Option<&OsStr>, no_auto_connect: Option<&OsStr>) -> bool {
    let one = Some(OsStr::new("1"));
    debug == one && no_auto_connect == one
}

/// Whether this launch's environment skips auto-connect.
pub fn env_skips_auto_connect() -> bool {
    skips_auto_connect(
        std::env::var_os(ENV_VAR).as_deref(),
        std::env::var_os(NO_AUTO_CONNECT_VAR).as_deref(),
    )
}

/// Where the environment asks for the log, and a line to start it with
/// when it can't go where it should.
fn env_path() -> (Option<PathBuf>, Option<String>) {
    path_for(std::env::var_os(ENV_VAR).as_deref())
}

/// [`env_path`] for the value `setting` of `AUDIOSYNC_DEBUG`.
#[cfg(not(target_os = "linux"))]
fn path_for(setting: Option<&OsStr>) -> (Option<PathBuf>, Option<String>) {
    let dir = log_dir(crate::package::current(), std::env::temp_dir());
    (dir.and_then(|dir| log_path(setting, &dir)), None)
}

/// On Linux the log lives in the state folder, which outlasts a sign-out
/// (`crate::os::xdg::debug_log_file`); the temporary folder only when that
/// can't be made.
#[cfg(target_os = "linux")]
fn path_for(setting: Option<&OsStr>) -> (Option<PathBuf>, Option<String>) {
    let Some(fallback) = log_path(setting, &std::env::temp_dir()) else {
        return (None, None);
    };
    match crate::os::xdg::debug_log_file(crate::os::xdg::state_base()) {
        Ok(path) => (Some(path), None),
        Err(error) => (
            Some(fallback),
            Some(format!(
                "debug log: the state folder can't be used ({error}); writing to the temporary folder"
            )),
        ),
    }
}

/// How long a panic's line waits to reach the file.
const PANIC_FLUSH: Duration = Duration::from_secs(1);

/// Installs a panic hook that writes `panic on thread <name>: latest panic
/// at <file>:<line>` to `log`, or while it's off appends it to the file it
/// would use, after running the hook that was there before, the core's,
/// which notes the location (S205). Never the message: it may hold anything.
pub fn log_panics(log: DebugLog) {
    audiosync_core::ffi::airplay::panic_mark();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mark = audiosync_core::ffi::airplay::panic_mark();
        previous(info);
        let at = audiosync_core::ffi::airplay::latest_panic_since(mark);
        let name = thread::current().name().unwrap_or("unnamed").to_owned();
        // Found only now: on Linux finding it makes the state folder.
        let fallback = (!log.enabled())
            .then(|| path_for(Some(OsStr::new("1"))).0)
            .flatten();
        note_panic(
            &log,
            fallback.as_deref(),
            format!("panic on thread {name}: {at}"),
        );
    }));
}

/// Writes a panic's `line` to `log`, or while it's off appends it to
/// `fallback`, and waits a moment for it to land: a panic on the main thread
/// ends the app.
fn note_panic(log: &DebugLog, fallback: Option<&Path>, line: String) {
    let opened;
    let log = if log.enabled() {
        log
    } else {
        opened = DebugLog::open(fallback.map(Path::to_path_buf), MAX_BYTES, false);
        &opened
    };
    log.log(|| line);
    log.flush(PANIC_FLUSH);
}

/// A writer that counts the bytes it passes on.
struct Counted<W> {
    inner: W,
    written: u64,
}

impl<W: Write> Write for Counted<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// The writer thread: appends each line and flushes whenever no request
/// waits, until every clone of the log is gone. A line that can't be
/// written is dropped. The file never passes `max_bytes`, `written` of them
/// before the first line: a line that would leave no room for the line saying
/// the log is full is replaced by it, and later lines are dropped. A file
/// that already ends with that line takes no more.
fn write_requests(requests: &Receiver<Request>, file: File, written: u64, max_bytes: u64) {
    let full = format!("the debug log is full ({max_bytes} bytes); later lines are dropped");
    let mut stopped = ends_with(&file, format!("{full}\n").as_bytes());
    let mut stop = Vec::new();
    let _ = write_line(&mut stop, UNIX_EPOCH, &full);
    let stop_len = stop.len() as u64;
    let mut out = Counted {
        inner: BufWriter::new(file),
        written,
    };
    while let Ok(request) = requests.recv() {
        let mut next = Some(request);
        while let Some(request) = next {
            match request {
                Request::Line(time, text) if !stopped => {
                    let mut line = Vec::new();
                    let _ = write_line(&mut line, time, &text);
                    if out.written + line.len() as u64 + stop_len <= max_bytes {
                        let _ = out.write_all(&line);
                    } else {
                        stopped = true;
                        if out.written + stop_len <= max_bytes {
                            line.clear();
                            let _ = write_line(&mut line, time, &full);
                            let _ = out.write_all(&line);
                        }
                    }
                }
                Request::Line(..) => {}
                Request::Flush(done) => {
                    let _ = out.flush();
                    let _ = done.send(());
                }
                #[cfg(test)]
                Request::Hold(held, release) => {
                    let _ = held.send(());
                    let _ = release.recv();
                }
            }
            next = requests.try_recv().ok();
        }
        let _ = out.flush();
    }
}

/// Whether `file` ends with `tail`; false when it can't be read.
fn ends_with(mut file: &File, tail: &[u8]) -> bool {
    let mut end = vec![0; tail.len()];
    let back = -i64::try_from(tail.len()).unwrap_or(i64::MAX);
    file.seek(SeekFrom::End(back)).is_ok() && file.read_exact(&mut end).is_ok() && end == tail
}

/// What starts each line of a message after its first, in place of a stamp.
const CONTINUATION: &str = "    | ";

/// Writes `text` stamped with `time`. A line after the first starts with
/// [`CONTINUATION`], and every other control character shows escaped (`\r`,
/// `\x1b`), so text from a device can't pass for an entry of its own.
fn write_line(out: &mut impl Write, time: SystemTime, text: &str) -> io::Result<()> {
    let stamp = utc_timestamp(time);
    let mut lines = text.split_terminator('\n');
    write!(out, "{stamp}")?;
    if let Some(first) = lines.next() {
        out.write_all(b" ")?;
        write_escaped(out, first)?;
    }
    writeln!(out)?;
    for line in lines {
        out.write_all(CONTINUATION.as_bytes())?;
        write_escaped(out, line)?;
        writeln!(out)?;
    }
    Ok(())
}

fn write_escaped(out: &mut impl Write, text: &str) -> io::Result<()> {
    let mut rest = text;
    while let Some(at) = rest.find(char::is_control) {
        out.write_all(&rest.as_bytes()[..at])?;
        let control = rest[at..].chars().next().unwrap_or_default();
        match control {
            '\r' => out.write_all(b"\\r")?,
            '\t' => out.write_all(b"\\t")?,
            other => write!(out, "\\x{:02x}", u32::from(other))?,
        }
        rest = &rest[at + control.len_utf8()..];
    }
    out.write_all(rest.as_bytes())
}

/// `time` in UTC, to the millisecond, as `2026-10-18T17:52:13.456Z`. A time
/// before 1970 shows as the start of 1970.
pub fn utc_timestamp(time: SystemTime) -> String {
    let since_epoch = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let seconds = since_epoch.as_secs();
    let (year, month, day) = civil_date(seconds / 86_400);
    let second_of_day = seconds % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        second_of_day / 3_600,
        second_of_day % 3_600 / 60,
        second_of_day % 60,
        since_epoch.subsec_millis(),
    )
}

/// The date (year, month 1 to 12, day 1 to 31) of the day `days` after
/// 1970-01-01, in the Gregorian calendar.
///
/// It counts in years that start on 1 March, so a leap day is the last day
/// of its year, and in eras of 400 years (146 097 days), after which the
/// calendar repeats.
fn civil_date(days: u64) -> (u64, u64, u64) {
    // Days since 0000-03-01, which is 719 468 days before 1970-01-01.
    let days = days + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    // Each 4-year cycle has a leap day (1 461 days), except the last of each
    // 100 years (36 524 days); the era's last day ends its 400th year.
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    // From March, five months always span 153 days (31 30 31 30 31).
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = era * 400 + year_of_era + u64::from(month <= 2);
    (year, month, day)
}

/// Held for its whole run by every test that panics on purpose or reads
/// where the latest panic happened, so no other panic lands in between.
#[cfg(test)]
pub static PANIC_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// How long a test waits for the writer thread.
#[cfg(test)]
pub const TEST_FLUSH: Duration = Duration::from_secs(10);

/// A new, empty folder for the test `name`, in the build's target folder
/// next to the test executable, never in a folder anything else shares.
#[cfg(test)]
pub fn test_dir(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("the test executable has a path");
    let dir = exe
        .parent()
        .and_then(Path::parent)
        .expect("the test executable is in the target folder")
        .join("debug-log-tests")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the test folder can be made");
    dir
}

/// The lines of the log at `path`, in order, without their time stamps or
/// continuation marks. Panics on a line that starts with neither.
#[cfg(test)]
pub fn read_messages(path: &Path) -> Vec<String> {
    const PATTERN: &str = "dddd-dd-ddTdd:dd:dd.dddZ";
    let text = std::fs::read_to_string(path).expect("the log file is there");
    text.lines()
        .map(|line| {
            if let Some(continued) = line.strip_prefix(CONTINUATION) {
                return continued.to_owned();
            }
            let stamp = line.get(..PATTERN.len()).unwrap_or(line);
            let stamped = stamp.len() == PATTERN.len()
                && stamp
                    .chars()
                    .zip(PATTERN.chars())
                    .all(|(c, p)| if p == 'd' { c.is_ascii_digit() } else { c == p });
            assert!(stamped, "{line:?} starts with a time stamp");
            let message = &line[PATTERN.len()..];
            message.strip_prefix(' ').unwrap_or(message).to_owned()
        })
        .collect()
}

/// Asserts that `expected` appear in `messages` in this order, each within
/// one message, with any other messages between them.
#[cfg(test)]
pub fn assert_in_order(messages: &[String], expected: &[&str]) {
    let mut rest = messages.iter();
    for part in expected {
        assert!(
            rest.any(|message| message.contains(part)),
            "{part:?} follows in the log:\n{}",
            messages.join("\n")
        );
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs;

    use super::*;

    // covers: S475
    #[test]
    fn a_test_copy_logs_to_a_file_of_its_own() {
        assert_eq!(
            file_name_for(FILE_NAME, Some("test")),
            "audiosync-debug-test.log"
        );
        assert_eq!(file_name_for("debug.log", Some("a")), "debug-a.log");
        assert_eq!(file_name_for(FILE_NAME, None), FILE_NAME);
    }

    // covers: S489
    #[test]
    fn a_second_launch_keeps_the_first_runs_log_as_prev() {
        let dir = test_dir("keep-previous");
        for (name, prev) in [
            (FILE_NAME, "audiosync-debug.prev.log"),
            ("audiosync-debug-test.log", "audiosync-debug-test.prev.log"),
        ] {
            let path = dir.join(name);
            for run in ["first run", "second run"] {
                let log = DebugLog::at_launch(Some(path.clone()), false);
                log.log(|| run.to_owned());
                assert!(log.flush(TEST_FLUSH));
            }
            let kept = fs::read_to_string(dir.join(prev)).unwrap_or_default();
            let current = fs::read_to_string(&path).expect("the log is there");
            assert!(
                kept.contains("first run") && !kept.contains("second run"),
                "{prev}: {kept:?}"
            );
            assert!(
                current.contains("second run") && !current.contains("first run"),
                "{name}: {current:?}"
            );
        }
    }

    // covers: S170
    #[test]
    fn the_log_is_on_only_when_audiosync_debug_is_exactly_1() {
        let dir = Path::new("logs");
        assert_eq!(
            log_path(Some(OsStr::new("1")), dir),
            Some(dir.join("audiosync-debug.log"))
        );
        for value in ["0", "", "true", "yes", " 1", "1 ", "01", "11"] {
            assert_eq!(log_path(Some(OsStr::new(value)), dir), None, "{value:?}");
        }
        assert_eq!(log_path(None, dir), None);
    }

    #[test]
    fn a_packaged_copy_logs_to_the_package_cache_folder_only() {
        let temp = PathBuf::from("temp");
        let package = crate::package::Package {
            full_name: "AudioSync_0.8.0.0_x64__test".to_owned(),
            local_folder: None,
            local_cache: Some(PathBuf::from("package").join("LocalCache")),
        };
        assert_eq!(log_dir(Some(&package), temp.clone()), package.local_cache);
        let no_cache = crate::package::Package {
            local_cache: None,
            ..package
        };
        // Never the temporary folder, which the exe's copy logs to.
        assert_eq!(log_dir(Some(&no_cache), temp.clone()), None);
        assert_eq!(log_dir(None, temp.clone()), Some(temp));
    }

    #[test]
    fn a_panic_line_reaches_the_log_or_while_it_is_off_the_file_it_would_use() {
        let dir = test_dir("panic-line");
        let on = dir.join("on.log");
        let log = DebugLog::new(Some(on.clone()));
        let off = dir.join("off.log");
        note_panic(&log, Some(&off), "panic on thread a".to_owned());
        assert_eq!(read_messages(&on), ["panic on thread a"]);
        assert!(!off.exists(), "an open log takes the line");
        note_panic(
            &DebugLog::default(),
            Some(&off),
            "panic on thread b".to_owned(),
        );
        note_panic(
            &DebugLog::default(),
            Some(&off),
            "panic on thread c".to_owned(),
        );
        assert_eq!(
            read_messages(&off),
            ["panic on thread b", "panic on thread c"]
        );
        let _ = fs::remove_dir_all(dir);
    }

    // covers: S170
    #[test]
    fn a_log_that_is_off_creates_no_file_and_builds_no_message() {
        let dir = test_dir("log-off");
        for setting in [None, Some(OsStr::new("0")), Some(OsStr::new("true"))] {
            let log = DebugLog::new(log_path(setting, &dir));
            assert!(!log.enabled());
            let built = Cell::new(false);
            log.log(|| {
                built.set(true);
                "built".to_owned()
            });
            assert!(!built.get(), "the message isn't built");
            assert!(log.flush(TEST_FLUSH));
            assert!(!dir.join(FILE_NAME).exists(), "{setting:?} writes no file");
        }
        let _ = fs::remove_dir_all(dir);
    }

    // covers: S170
    #[test]
    fn lines_are_appended_in_order_each_with_a_time_stamp() {
        let dir = test_dir("log-order");
        let log = DebugLog::new(log_path(Some(OsStr::new("1")), &dir));
        assert!(log.enabled());
        let built = Cell::new(false);
        log.log(|| {
            built.set(true);
            "first".to_owned()
        });
        assert!(built.get(), "the message is built while the log is on");
        let clone = log.clone();
        clone.log(|| "second".to_owned());
        log.log(|| "third, with two\nlines".to_owned());
        log.log(String::new);
        log.log(|| "Den\r\n2026-01-01T00:00:00.000Z forged\t\u{1b}[2J\u{85}".to_owned());
        assert!(log.flush(TEST_FLUSH));
        assert_eq!(
            read_messages(&dir.join(FILE_NAME)),
            [
                "first",
                "second",
                "third, with two",
                "lines",
                "",
                r"Den\r",
                r"2026-01-01T00:00:00.000Z forged\t\x1b[2J\x85"
            ]
        );
        let text = fs::read_to_string(dir.join(FILE_NAME)).expect("the log file is there");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 7, "{text:?}");
        assert_eq!(lines[3], "    | lines");
        assert!(lines[5].ends_with(r"Z Den\r"));
        assert_eq!(
            lines[6], r"    | 2026-01-01T00:00:00.000Z forged\t\x1b[2J\x85",
            "a forged entry stays marked as a continuation"
        );
        let _ = fs::remove_dir_all(dir);
    }

    // covers: S131, S170
    #[test]
    fn logging_never_waits_for_a_stuck_writer_and_the_lines_land_once_it_drains() {
        let dir = test_dir("log-stuck-writer");
        let log = DebugLog::new(log_path(Some(OsStr::new("1")), &dir));
        log.log(|| "before".to_owned());
        let (held, holding) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let writer = log.writer.as_ref().expect("the log is on");
        assert!(writer.send(Request::Hold(held, released)).is_ok());
        assert!(holding.recv_timeout(Duration::from_secs(2)).is_ok());
        let (done, finished) = mpsc::channel();
        let logger = log.clone();
        thread::spawn(move || {
            for n in 0..100 {
                logger.log(|| format!("held {n}"));
            }
            let _ = done.send(());
        });
        assert!(
            finished.recv_timeout(Duration::from_secs(2)).is_ok(),
            "logging returns while the writer is stuck"
        );
        drop(release);
        assert!(log.flush(TEST_FLUSH));
        let messages = read_messages(&dir.join(FILE_NAME));
        assert_eq!(messages.len(), 101);
        assert_in_order(&messages, &["before", "held 0", "held 99"]);
        let _ = fs::remove_dir_all(dir);
    }

    // covers: S170
    #[test]
    fn each_launch_empties_the_last_log() {
        let dir = test_dir("log-truncate");
        let path = dir.join(FILE_NAME);
        fs::write(&path, "2026-10-18T17:52:13.456Z the last launch\n").unwrap();
        let log = DebugLog::new(Some(path.clone()));
        assert!(log.flush(TEST_FLUSH));
        assert_eq!(fs::read_to_string(&path).unwrap(), "");
        log.log(|| "this launch".to_owned());
        assert!(log.flush(TEST_FLUSH));
        assert_eq!(read_messages(&path), ["this launch"]);
        let _ = fs::remove_dir_all(dir);
    }

    // covers: S170, S309
    #[test]
    fn a_relaunched_start_keeps_the_log_and_a_plain_start_empties_it() {
        let dir = test_dir("log-relaunch");
        let path = dir.join(FILE_NAME);
        let old = DebugLog::new(Some(path.clone()));
        old.log(|| "updater: signature of 0.7.2 verified".to_owned());
        assert!(old.flush(TEST_FLUSH));
        let relaunched = DebugLog::at_launch(Some(path.clone()), true);
        relaunched.log(|| "the relaunched copy".to_owned());
        assert!(relaunched.flush(TEST_FLUSH));
        assert_eq!(
            read_messages(&path),
            [
                "updater: signature of 0.7.2 verified",
                "the relaunched copy"
            ]
        );
        let plain = DebugLog::at_launch(Some(path.clone()), false);
        plain.log(|| "a plain start".to_owned());
        assert!(plain.flush(TEST_FLUSH));
        assert_eq!(read_messages(&path), ["a plain start"]);
        let _ = fs::remove_dir_all(dir);
    }

    // covers: S170
    #[test]
    fn a_second_launch_adds_to_the_running_copys_log() {
        let dir = test_dir("log-second-launch");
        let path = dir.join(FILE_NAME);
        let running = DebugLog::new(Some(path.clone()));
        running.log(|| "the running copy".to_owned());
        assert!(running.flush(TEST_FLUSH));
        let second = DebugLog::open(Some(path.clone()), MAX_BYTES, false);
        second.log(|| "the second launch".to_owned());
        assert!(second.flush(TEST_FLUSH));
        assert_eq!(
            read_messages(&path),
            ["the running copy", "the second launch"]
        );
        let _ = fs::remove_dir_all(dir);
    }

    // covers: S170, S309
    #[test]
    fn an_append_to_a_full_log_adds_nothing() {
        let dir = test_dir("log-limit-append");
        let path = dir.join(FILE_NAME);
        let full = DebugLog::with_limit(Some(path.clone()), 200);
        for n in 0..20 {
            full.log(|| format!("line {n:02} of the old copy"));
        }
        assert!(full.flush(TEST_FLUSH));
        let before = fs::read_to_string(&path).unwrap();
        assert!(before.ends_with("later lines are dropped\n"), "{before}");
        let appended = DebugLog::open(Some(path.clone()), 200, false);
        appended.log(|| "the relaunched copy".to_owned());
        assert!(appended.flush(TEST_FLUSH));
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        let _ = fs::remove_dir_all(dir);
    }

    // covers: S170
    #[test]
    fn a_relaunch_after_a_rejected_long_line_adds_nothing() {
        let dir = test_dir("log-limit-relaunch");
        let path = dir.join(FILE_NAME);
        let full = DebugLog::with_limit(Some(path.clone()), 300);
        full.log(|| "a".to_owned());
        full.log(|| "x".repeat(200));
        assert!(full.flush(TEST_FLUSH));
        let before = fs::read_to_string(&path).unwrap();
        assert!(before.ends_with("later lines are dropped\n"), "{before}");
        let appended = DebugLog::open(Some(path.clone()), 300, false);
        appended.log(|| "the relaunched copy".to_owned());
        assert!(appended.flush(TEST_FLUSH));
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        let _ = fs::remove_dir_all(dir);
    }

    // covers: S170
    #[test]
    fn the_log_stops_growing_at_its_limit() {
        let dir = test_dir("log-limit");
        let path = dir.join(FILE_NAME);
        let log = DebugLog::with_limit(Some(path.clone()), 200);
        for n in 0..20 {
            log.log(|| format!("line {n:02} of a long run"));
        }
        assert!(log.flush(TEST_FLUSH));
        let messages = read_messages(&path);
        assert!(messages.len() < 20, "{} lines", messages.len());
        assert!(messages[0].starts_with("line 00"));
        let full = "the debug log is full (200 bytes); later lines are dropped";
        assert_eq!(messages.last().map(String::as_str), Some(full));
        assert_eq!(messages.iter().filter(|m| m.as_str() == full).count(), 1);
        let size = fs::metadata(&path).unwrap().len();
        assert!(size < 200 + 2 * 128, "{size} bytes");
        let _ = fs::remove_dir_all(dir);
    }

    // covers: S170
    #[test]
    fn the_log_never_passes_its_limit_with_the_stop_line_included() {
        let dir = test_dir("log-limit-exact");
        let path = dir.join(FILE_NAME);
        let log = DebugLog::with_limit(Some(path.clone()), 200);
        for n in 0..20 {
            log.log(|| format!("line {n:02} of a long run"));
        }
        assert!(log.flush(TEST_FLUSH));
        let size = fs::metadata(&path).unwrap().len();
        assert!(size <= 200, "{size} bytes");
        let full = "the debug log is full (200 bytes); later lines are dropped";
        assert_eq!(read_messages(&path).last().map(String::as_str), Some(full));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn lines_land_at_the_end_after_the_file_was_emptied_meanwhile() {
        let dir = test_dir("log-append");
        let path = dir.join(FILE_NAME);
        let log = DebugLog::new(Some(path.clone()));
        log.log(|| "before someone empties the file".to_owned());
        assert!(log.flush(TEST_FLUSH));
        fs::write(&path, "").unwrap();
        log.log(|| "after".to_owned());
        assert!(log.flush(TEST_FLUSH));
        let bytes = fs::read(&path).unwrap();
        assert!(!bytes.contains(&0), "no gap of NUL bytes");
        assert_eq!(read_messages(&path), ["after"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(target_os = "linux")]
    // covers: S170
    #[test]
    fn the_log_file_is_private_to_this_user_and_a_symlink_is_refused() {
        use std::os::unix::fs::PermissionsExt;

        let dir = test_dir("private");
        let fresh = dir.join(FILE_NAME);
        let log = DebugLog::new(Some(fresh.clone()));
        assert!(log.enabled());
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&fresh), 0o600, "a new log");

        let older = dir.join("older.log");
        std::fs::write(&older, "").unwrap();
        std::fs::set_permissions(&older, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(DebugLog::new(Some(older.clone())).enabled());
        assert_eq!(mode(&older), 0o600, "an older log readable by everyone");

        let link = dir.join("link.log");
        std::os::unix::fs::symlink(&older, &link).unwrap();
        assert!(!DebugLog::new(Some(link)).enabled());
        let hard = dir.join("hard.log");
        std::fs::hard_link(&older, &hard).unwrap();
        assert!(!DebugLog::new(Some(hard)).enabled());
    }

    // covers: S170
    #[test]
    fn a_log_whose_file_cant_be_made_is_off() {
        let dir = test_dir("log-no-folder");
        let log = DebugLog::new(Some(dir.join("missing").join(FILE_NAME)));
        assert!(!log.enabled());
        let _ = fs::remove_dir_all(dir);
    }

    // covers: S170
    #[test]
    fn times_are_utc_to_the_millisecond() {
        let at = |seconds: u64, millis: u64| {
            utc_timestamp(UNIX_EPOCH + Duration::from_millis(seconds * 1_000 + millis))
        };
        assert_eq!(at(0, 0), "1970-01-01T00:00:00.000Z");
        // A leap day in a year divisible by 400.
        assert_eq!(at(951_868_799, 999), "2000-02-29T23:59:59.999Z");
        // The last day of a leap year.
        assert_eq!(at(1_735_689_599, 7), "2024-12-31T23:59:59.007Z");
        assert_eq!(at(1_792_345_933, 456), "2026-10-18T17:52:13.456Z");
        // 2100 is no leap year: 28 February is followed by 1 March.
        assert_eq!(at(4_107_542_399, 0), "2100-02-28T23:59:59.000Z");
        assert_eq!(at(4_107_542_400, 0), "2100-03-01T00:00:00.000Z");
        let before = UNIX_EPOCH - Duration::from_secs(1);
        assert_eq!(utc_timestamp(before), "1970-01-01T00:00:00.000Z");
    }

    // covers: S170
    #[test]
    fn every_day_follows_the_one_before() {
        let leap = |year: u64| {
            year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
        };
        let month_length = |year: u64, month: u64| match month {
            2 if leap(year) => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        let mut last = civil_date(0);
        assert_eq!(last, (1970, 1, 1));
        // Over 400 years, past the century years 2000, 2100, 2200 and 2300.
        for days in 1..=146_097 {
            let date = civil_date(days);
            let (year, month, day) = last;
            let expected = if day < month_length(year, month) {
                (year, month, day + 1)
            } else if month < 12 {
                (year, month + 1, 1)
            } else {
                (year + 1, 1, 1)
            };
            assert_eq!(date, expected, "the day after {last:?}");
            last = date;
        }
        // The calendar repeats every 400 years.
        assert_eq!(last, (2370, 1, 1));
    }
}
