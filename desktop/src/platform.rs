//! The few calls that differ between Windows and the hosts the UI is
//! developed on. Only the Windows versions ship; elsewhere the app skips the
//! version check and reports errors on stderr.

use crate::debug_log::DebugLog;
use crate::os_version::OsVersion;

/// The version of the running Windows, or `None` when it can't be read (and
/// on other hosts).
///
/// Uses `RtlGetVersion`: `GetVersionEx` reports whatever the application
/// manifest declares support for, not the real version.
#[cfg(windows)]
pub fn windows_version() -> Option<OsVersion> {
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a valid, writable OSVERSIONINFOW whose size field is
    // set, which is all RtlGetVersion needs.
    let status = unsafe { RtlGetVersion(&mut info) };
    status.is_ok().then_some(OsVersion {
        major: info.dwMajorVersion,
        minor: info.dwMinorVersion,
        build: info.dwBuildNumber,
    })
}

#[cfg(not(windows))]
pub fn windows_version() -> Option<OsVersion> {
    None
}

/// The double-click time the user set in Windows, in milliseconds.
#[cfg(windows)]
pub fn double_click_ms() -> i64 {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;

    // SAFETY: GetDoubleClickTime takes no arguments and only reads a setting.
    double_click_or_default(unsafe { GetDoubleClickTime() })
}

#[cfg(not(windows))]
pub fn double_click_ms() -> i64 {
    DEFAULT_DOUBLE_CLICK_MS
}

/// Whether Windows' Animation effects (Settings > Accessibility > Visual
/// effects) are on; on when the setting can't be read.
#[cfg(windows)]
pub fn animation_effects() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    use windows::core::BOOL;

    let mut on = BOOL(1);
    // SAFETY: `on` is a writable BOOL, which this setting's read fills in.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(std::ptr::from_mut(&mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    read.is_err() || on.as_bool()
}

/// Whether the desktop's animations are on, as the settings portal gives
/// GNOME's `enable-animations`; on until it is read and when it can't be.
/// Read once, off the UI thread: a missing portal can take the bus's
/// timeout to answer.
#[cfg(target_os = "linux")]
pub fn animation_effects() -> bool {
    use std::sync::{Once, OnceLock};

    static READ: Once = Once::new();
    static ON: OnceLock<bool> = OnceLock::new();
    READ.call_once(|| {
        std::thread::spawn(|| {
            let read = || -> zbus::Result<bool> {
                let reply = zbus::blocking::Connection::session()?.call_method(
                    Some("org.freedesktop.portal.Desktop"),
                    "/org/freedesktop/portal/desktop",
                    Some("org.freedesktop.portal.Settings"),
                    "ReadOne",
                    &("org.gnome.desktop.interface", "enable-animations"),
                )?;
                let value: zbus::zvariant::OwnedValue = reply.body().deserialize()?;
                Ok(bool::try_from(value)?)
            };
            let _ = ON.set(animations_read(read().ok()));
        });
    });
    animations_read(ON.get().copied())
}

/// The Mac moves unless Reduce Motion is on (AmbientArt.swift:99-104), so
/// only an explicit `false` turns motion off.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn animations_read(enable_animations: Option<bool>) -> bool {
    enable_animations.unwrap_or(true)
}

/// Whether a screen reader such as Narrator is running, so controls shown
/// only on hover stay visible to it, as the Mac shows them under VoiceOver.
#[cfg(windows)]
pub fn screen_reader_on() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETSCREENREADER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    use windows::core::BOOL;

    let mut on = BOOL(0);
    // SAFETY: `on` is a writable BOOL, which this setting's read fills in.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETSCREENREADER,
            0,
            Some(std::ptr::from_mut(&mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    screen_reader_read(read.is_ok(), on.as_bool())
}

/// Whether AT-SPI reports a screen reader such as Orca, which sets its
/// `ScreenReaderEnabled`. Read off the UI thread, since a missing bus can take
/// its timeout to answer, so a call returns what the previous read found and
/// a read that changes it is handed to the `screen_reader_changed` hook.
#[cfg(target_os = "linux")]
pub fn screen_reader_on() -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};

    static ON: AtomicBool = AtomicBool::new(false);
    static READING: AtomicBool = AtomicBool::new(false);
    if !READING.swap(true, Ordering::AcqRel) {
        std::thread::spawn(|| {
            let on = at_spi_screen_reader();
            if ON.swap(on, Ordering::AcqRel) != on
                && let Some(changed) = SCREEN_READER_CHANGED.get()
            {
                changed(on);
            }
            READING.store(false, Ordering::Release);
        });
    }
    ON.load(Ordering::Acquire)
}

/// AT-SPI's `ScreenReaderEnabled`, read on the calling thread; off when the
/// bus or the property can't be read.
#[cfg(target_os = "linux")]
fn at_spi_screen_reader() -> bool {
    let read = || -> zbus::Result<bool> {
        let reply = zbus::blocking::Connection::session()?.call_method(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.a11y.Status", "ScreenReaderEnabled"),
        )?;
        let value: zbus::zvariant::OwnedValue = reply.body().deserialize()?;
        Ok(bool::try_from(value)?)
    };
    let read = read();
    screen_reader_read(read.is_ok(), read.unwrap_or(false))
}

#[cfg(target_os = "linux")]
static SCREEN_READER_CHANGED: std::sync::OnceLock<Box<dyn Fn(bool) + Send + Sync>> =
    std::sync::OnceLock::new();

/// Called off the UI thread with a screen reader read that differs from the
/// last one, so Orca started while the window has focus shows on the next open.
#[cfg(target_os = "linux")]
pub fn screen_reader_changed(changed: impl Fn(bool) + Send + Sync + 'static) {
    let _ = SCREEN_READER_CHANGED.set(Box::new(changed));
}

/// No desktop-wide screen reader flag is read off Windows and Linux.
#[cfg(not(any(windows, target_os = "linux")))]
pub fn screen_reader_on() -> bool {
    false
}

/// Off when the setting can't be read, so nothing shows that hover would hide.
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
pub fn screen_reader_read(read_ok: bool, on: bool) -> bool {
    read_ok && on
}

/// Windows' own default double-click time.
pub const DEFAULT_DOUBLE_CLICK_MS: i64 = 500;

/// Windows caps the setting at 5000 ms; 0 would make every click a single one.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn double_click_or_default(ms: u32) -> i64 {
    if ms == 0 {
        DEFAULT_DOUBLE_CLICK_MS
    } else {
        i64::from(ms.min(5000))
    }
}

/// The system the app runs on, for the debug log: the Windows version with
/// its update revision and release name, the app's architecture and, when
/// it differs, the PC's, and the local time, which tells how the log's UTC
/// times map to the PC's clock.
#[cfg(windows)]
pub fn system_summary() -> String {
    use windows::core::w;

    let version = windows_version().map_or_else(
        || "Windows, version unknown".to_owned(),
        |v| format!("Windows {}.{}.{}", v.major, v.minor, v.build),
    );
    let revision = registry_u32(
        w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
        w!("UBR"),
    )
    .map_or_else(String::new, |revision| format!(".{revision}"));
    let release = registry_string(
        w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
        w!("DisplayVersion"),
    )
    .map_or_else(String::new, |name| format!(" ({name})"));
    let arch = std::env::consts::ARCH;
    let machine = match native_machine() {
        Some(native) if native != arch => format!("{arch} build, running on {native}"),
        _ => arch.to_owned(),
    };
    format!(
        "{version}{revision}{release}, {machine}, local time {}",
        log_time()
    )
}

/// The system the app runs on, for the debug log: the distribution named
/// by `/etc/os-release`, the kernel release, the architecture and the
/// local time.
#[cfg(target_os = "linux")]
pub fn system_summary() -> String {
    let os_release = std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
        .ok();
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").ok();
    linux_summary(
        os_release.as_deref(),
        kernel.as_deref(),
        std::env::consts::ARCH,
        &log_time(),
    )
}

/// Hours and minutes at `seconds` since the Unix epoch, on a clock
/// `utc_offset` seconds ahead of UTC.
#[cfg_attr(windows, allow(dead_code))]
pub fn clock_at(seconds: i64, utc_offset: i64) -> String {
    let minutes = (seconds + utc_offset).div_euclid(60).rem_euclid(24 * 60);
    format!("{:02}.{:02}", minutes / 60, minutes % 60)
}

/// The debug log's local time at `seconds` since the Unix epoch, on a clock
/// `utc_offset` seconds ahead of UTC, as the Mac writes it, whatever the
/// user's format: date, seconds and the offset.
pub fn log_clock_at(seconds: i64, utc_offset: i64) -> String {
    let local = seconds + utc_offset;
    let days = local.div_euclid(86_400);
    let time = local.rem_euclid(86_400);
    // Days to a civil date, with years counted from March so the leap day ends one.
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * march_month + 2) / 5 + 1;
    let month = if march_month < 10 {
        march_month + 3
    } else {
        march_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    let sign = if utc_offset < 0 { '-' } else { '+' };
    let offset = utc_offset.abs() / 60;
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} {sign}{:02}:{:02}",
        time / 3600,
        time / 60 % 60,
        time % 60,
        offset / 60,
        offset % 60
    )
}

/// Seconds since the Unix epoch at a date and time of the proleptic
/// Gregorian calendar.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn civil_seconds(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> i64 {
    let march_year = if month <= 2 { year - 1 } else { year };
    let era = march_year.div_euclid(400);
    let year_of_era = march_year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    days * 86_400 + hour * 3600 + minute * 60 + second
}

/// The Linux line of the debug log, from the text of `os-release`, the
/// kernel release, the architecture and the local time.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn linux_summary(
    os_release: Option<&str>,
    kernel: Option<&str>,
    arch: &str,
    local_time: &str,
) -> String {
    let name = os_release
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("PRETTY_NAME="))
        })
        .map(|value| value.trim().trim_matches(['"', '\'']))
        .filter(|name| !name.is_empty())
        .unwrap_or("Linux");
    let kernel = kernel.map_or_else(
        || "version unknown".to_owned(),
        |kernel| format!("kernel {}", kernel.trim()),
    );
    format!("{name}, {kernel}, {arch}, local time {local_time}")
}

/// The computer's name from the kernel's hostname file, else `$HOSTNAME`,
/// which an app started from the menu or at login doesn't get.
#[cfg_attr(windows, allow(dead_code))]
pub fn computer_name_from(hostname_file: Option<&str>, env: Option<String>) -> Option<String> {
    hostname_file
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or(env)
}

/// The host's name as the debug log's first line gives it, from Rust's
/// name for the OS.
pub fn host_name(os: &str) -> &str {
    match os {
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn system_summary() -> String {
    format!(
        "{} on {}, not Windows: example speakers only",
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

/// The PC's own architecture, by the names Rust gives them, even when the
/// app runs emulated (an x64 build on an ARM64 PC); `None` when it can't be
/// read or has no such name.
#[cfg(windows)]
pub(crate) fn native_machine() -> Option<&'static str> {
    use windows::Win32::System::SystemInformation::{
        IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64,
        IMAGE_FILE_MACHINE_I386,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, IsWow64Process2};

    let mut process = IMAGE_FILE_MACHINE::default();
    let mut native = IMAGE_FILE_MACHINE::default();
    // SAFETY: both pointers are valid for writes of an IMAGE_FILE_MACHINE;
    // the current process's pseudo handle needs no closing.
    unsafe { IsWow64Process2(GetCurrentProcess(), &raw mut process, Some(&raw mut native)) }
        .ok()?;
    if native == IMAGE_FILE_MACHINE_AMD64 {
        Some("x86_64")
    } else if native == IMAGE_FILE_MACHINE_ARM64 {
        Some("aarch64")
    } else if native == IMAGE_FILE_MACHINE_I386 {
        Some("x86")
    } else {
        None
    }
}

/// A DWORD value of the key `key` under `HKEY_LOCAL_MACHINE`.
#[cfg(windows)]
fn registry_u32(key: windows::core::PCWSTR, name: windows::core::PCWSTR) -> Option<u32> {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};

    let mut value: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: `value` and `size` are valid for writes of a DWORD, which is
    // what RRF_RT_REG_DWORD limits the result to; the key and value names
    // are NUL-terminated UTF-16 literals.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&raw mut size),
        )
    };
    status.is_ok().then_some(value)
}

/// A short string value of the key `key` under `HKEY_LOCAL_MACHINE`; `None`
/// when it is missing or longer than 63 characters.
#[cfg(windows)]
fn registry_string(key: windows::core::PCWSTR, name: windows::core::PCWSTR) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};

    let mut text = [0u16; 64];
    let mut size = size_of_val(&text) as u32;
    // SAFETY: `text` is valid for writes of `size` bytes, and RegGetValueW
    // writes no more (it fails when the value doesn't fit) and terminates
    // the string; the key and value names are NUL-terminated UTF-16
    // literals.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            name,
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr().cast()),
            Some(&raw mut size),
        )
    };
    if status.is_err() {
        return None;
    }
    // The size is in bytes and counts the terminating NUL.
    let length = (size as usize / 2).saturating_sub(1).min(text.len());
    Some(String::from_utf16_lossy(&text[..length]))
}

/// Tells the user why the app stops: a message box on Windows, stderr
/// elsewhere, and on Linux a desktop notification too, since a start from
/// the app menu shows stderr nowhere.
#[cfg(windows)]
pub fn show_error(text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{
        MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MessageBoxW,
    };
    use windows::core::{HSTRING, w};

    let text = HSTRING::from(text);
    // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call,
    // and the message box has no owner window.
    unsafe {
        MessageBoxW(
            None,
            &text,
            w!("AudioSync"),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND | MB_TOPMOST,
        );
    }
}

#[cfg(not(windows))]
pub fn show_error(text: &str) {
    eprintln!("{text}");
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("notify-send")
        .args(["--app-name=AudioSync", "AudioSync", text])
        .status();
}

/// Opens a Settings page by its `ms-settings:` URI, through the shell the
/// way the Settings app documents for launching its pages. Returns whether
/// the shell took it. Off Windows, it only says which page it would open.
#[cfg(windows)]
pub fn open_settings(uri: &str) -> bool {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR, w};

    let uri = HSTRING::from(uri);
    // SAFETY: the operation and the URI are NUL-terminated UTF-16 that
    // outlive the call; no owner window, parameters or directory.
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &uri,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // Values above 32 mean success (ShellExecuteW's documented return).
    result.0 as usize > 32
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn open_settings(uri: &str) -> bool {
    eprintln!("would open {uri}");
    false
}

/// Whether a guide step's button for the page at `uri` can do anything:
/// on Linux only when a program that shows it is installed. Tests see every
/// page as available, whatever the machine running them has installed.
#[cfg(any(not(target_os = "linux"), test))]
pub fn can_open_settings(_uri: &str) -> bool {
    true
}

#[cfg(all(target_os = "linux", not(test)))]
pub fn can_open_settings(uri: &str) -> bool {
    linux_settings_program(uri).is_some()
}

/// The program on Linux that shows the page a Windows settings URI names,
/// for this desktop ([`crate::guide::linux_program`]).
#[cfg(target_os = "linux")]
fn linux_settings_program(uri: &str) -> Option<(&'static str, &'static [&'static str])> {
    use crate::guide::SettingsPage;

    let page = [
        SettingsPage::VolumeMixer,
        SettingsPage::Sound,
        SettingsPage::MicrophonePrivacy,
    ]
    .into_iter()
    .find(|page| page.uri() == uri)?;
    let desktops = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let path = std::env::var_os("PATH").unwrap_or_default();
    crate::guide::linux_program(page, &desktops, |program| {
        std::env::split_paths(&path).any(|dir| dir.join(program).is_file())
    })
}

/// Starts the program that shows the page `uri` names, without waiting for
/// it; false when none is installed or it couldn't start.
#[cfg(target_os = "linux")]
pub fn open_settings(uri: &str) -> bool {
    let Some((program, args)) = linux_settings_program(uri) else {
        return false;
    };
    match std::process::Command::new(program).args(args).spawn() {
        Ok(mut child) => {
            // Reaped when it exits, so it leaves no zombie behind.
            std::thread::spawn(move || child.wait());
            true
        }
        Err(_) => false,
    }
}

pub use crate::os::{log_time, notice_time};

/// The smallest outer size, in physical pixels, of a window whose inner size
/// may not go below `min` logical pixels at `dpi`, with a frame (borders,
/// title and menu bar) of `frame` physical pixels.
#[cfg(any(windows, test))]
pub fn min_track_size(min: (f64, f64), dpi: u32, frame: (i32, i32)) -> (i32, i32) {
    let scale = f64::from(dpi) / 96.0;
    let side = |logical: f64, frame: i32| (logical * scale).ceil() as i32 + frame;
    (side(min.0, frame.0), side(min.1, frame.1))
}

/// The outer size a move or resize that asked for `asked` gets, between the
/// smallest outer size `min` and the largest `max` (physical pixels); `min`
/// wins when the screen is too small for it.
#[cfg(any(windows, test))]
pub fn held_size(asked: (i32, i32), min: (i32, i32), max: (i32, i32)) -> (i32, i32) {
    (asked.0.min(max.0).max(min.0), asked.1.min(max.1).max(min.1))
}

/// The largest outer size along one side, from the tracking size metric in
/// physical pixels (`system`) and the same metric for the window's DPI
/// (`for_dpi`), which Windows rescales from the system DPI, so it comes out
/// short on a monitor scaled below the primary one. 0 means unreadable; with
/// neither, there is no largest size.
#[cfg(any(windows, test))]
pub fn largest_track_size(system: i32, for_dpi: i32) -> i32 {
    match system.max(for_dpi) {
        size if size > 0 => size,
        _ => i32::MAX,
    }
}

/// `min` (logical pixels, each below 65 536) in the one number a window
/// subclass carries, and back.
#[cfg(any(windows, test))]
fn pack_min_size(min: (f64, f64)) -> usize {
    let side = |logical: f64| logical.round().clamp(0.0, 65_535.0) as usize;
    (side(min.0) << 16) | side(min.1)
}

#[cfg(any(windows, test))]
fn unpack_min_size(packed: usize) -> (f64, f64) {
    ((packed >> 16) as f64, (packed & 0xffff) as f64)
}

/// Holds `window` at an inner size of at least `min` logical pixels, also
/// against another program's MoveWindow or SetWindowPos: Windows asks the
/// window for its smallest size (WM_GETMINMAXINFO) on every resize, and a
/// subclass answers after winit, whose minimum Slint resets when its layout
/// changes. A move also stops at the largest size Windows allows a window,
/// as for any other window. `false` while the native window doesn't exist
/// yet; repeating it only updates the size.
#[cfg(windows)]
pub fn hold_min_size(window: &slint::Window, min: (f64, f64)) -> bool {
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::SetWindowSubclass;

    window
        .with_winit_window(|window| {
            let Ok(handle) = window.window_handle() else {
                return false;
            };
            let RawWindowHandle::Win32(handle) = handle.as_raw() else {
                return false;
            };
            let hwnd = HWND(handle.hwnd.get() as *mut core::ffi::c_void);
            // SAFETY: `hwnd` is this thread's live window, and the procedure
            // only touches the structures its two messages point to.
            let held = unsafe {
                SetWindowSubclass(
                    hwnd,
                    Some(min_size_procedure),
                    MIN_SIZE_SUBCLASS,
                    pack_min_size(min),
                )
            }
            .as_bool();
            log_min_size_once(MinSizeEvent::Installed, || {
                if held {
                    format!("main window: minimum {} x {} held natively", min.0, min.1)
                } else {
                    "main window: the minimum size subclass did not install".to_owned()
                }
            });
            held
        })
        .unwrap_or(false)
}

#[cfg(not(windows))]
pub fn hold_min_size(_window: &slint::Window, _min: (f64, f64)) -> bool {
    false
}

/// Gives the window subclass behind `hold_min_size` the debug log, so a
/// launch shows whether it installed and which messages reach it.
pub fn set_min_size_log(log: DebugLog) {
    MIN_SIZE_LOG.with(|slot| *slot.borrow_mut() = Some(log));
}

#[derive(Clone, Copy)]
#[cfg(windows)]
enum MinSizeEvent {
    Installed = 1,
    MinMaxInfo = 2,
    Clamped = 4,
}

thread_local! {
    // A window procedure takes no context of ours; it runs on this thread.
    static MIN_SIZE_LOG: std::cell::RefCell<Option<DebugLog>> = const { std::cell::RefCell::new(None) };
    static MIN_SIZE_LOGGED: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Logs `event` the first time it happens on this thread.
#[cfg(windows)]
fn log_min_size_once(event: MinSizeEvent, message: impl FnOnce() -> String) {
    let bit = event as u8;
    if MIN_SIZE_LOGGED.with(|logged| logged.replace(logged.get() | bit)) & bit != 0 {
        return;
    }
    MIN_SIZE_LOG.with(|slot| {
        if let Some(log) = slot.borrow().as_ref() {
            log.log(message);
        }
    });
}

#[cfg(windows)]
const MIN_SIZE_SUBCLASS: usize = 0x4153_4d4e;

#[cfg(windows)]
unsafe extern "system" fn min_size_procedure(
    hwnd: windows::Win32::Foundation::HWND,
    message: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
    _id: usize,
    packed: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::HiDpi::{
        AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi,
    };
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GWL_STYLE, GetMenu, GetSystemMetrics, GetWindowLongW, IsIconic, IsZoomed,
        MINMAXINFO, SM_CXMAXTRACK, SM_CYMAXTRACK, SWP_NOSIZE, WINDOW_EX_STYLE, WINDOW_STYLE,
        WINDOWPOS, WM_GETMINMAXINFO, WM_NCDESTROY, WM_WINDOWPOSCHANGING,
    };

    if message == WM_NCDESTROY {
        // SAFETY: removes this procedure from the window being destroyed, as
        // the comctl32 subclass documentation asks.
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(min_size_procedure), MIN_SIZE_SUBCLASS) };
    }
    // SAFETY: passes the message on unchanged, as a subclass must.
    let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    if (message != WM_GETMINMAXINFO && message != WM_WINDOWPOSCHANGING) || lparam.0 == 0 {
        return result;
    }
    // SAFETY: `hwnd` is the live window this message is for.
    let (dpi, style, ex_style, has_menu, minimized, maximized) = unsafe {
        (
            GetDpiForWindow(hwnd),
            WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32),
            WINDOW_EX_STYLE(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32),
            !GetMenu(hwnd).is_invalid(),
            IsIconic(hwnd).as_bool(),
            IsZoomed(hwnd).as_bool(),
        )
    };
    let mut rect = RECT::default();
    // With a menu this counts one menu row; a menu wrapped to two rows is not measured.
    // SAFETY: `rect` is a valid, writable RECT.
    if unsafe { AdjustWindowRectExForDpi(&mut rect, style, has_menu, ex_style, dpi) }.is_err() {
        return result;
    }
    let frame = (rect.right - rect.left, rect.bottom - rect.top);
    let (width, height) = min_track_size(unpack_min_size(packed), dpi, frame);
    if message == WM_GETMINMAXINFO {
        log_min_size_once(MinSizeEvent::MinMaxInfo, || {
            format!("main window: WM_GETMINMAXINFO arrived, minimum {width} x {height} px")
        });
        // SAFETY: for WM_GETMINMAXINFO, `lparam` points to the MINMAXINFO
        // that Windows reads back once the message returns.
        let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
        info.ptMinTrackSize.x = info.ptMinTrackSize.x.max(width);
        info.ptMinTrackSize.y = info.ptMinTrackSize.y.max(height);
        return result;
    }
    // winit answers WM_WINDOWPOSCHANGING without DefWindowProc, which would
    // ask for WM_GETMINMAXINFO and keep the size between the tracking sizes,
    // so a move could make the window any size. Minimizing shrinks it on purpose.
    // SAFETY: for WM_WINDOWPOSCHANGING, `lparam` points to the WINDOWPOS
    // that Windows applies once the message returns.
    let position = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };
    if minimized || maximized || position.flags.contains(SWP_NOSIZE) {
        return result;
    }
    // SAFETY: both calls only read a system setting.
    let metric = |index| unsafe {
        largest_track_size(GetSystemMetrics(index), GetSystemMetricsForDpi(index, dpi))
    };
    let largest = (metric(SM_CXMAXTRACK), metric(SM_CYMAXTRACK));
    let clamped = held_size((position.cx, position.cy), (width, height), largest);
    if clamped != (position.cx, position.cy) {
        let asked = (position.cx, position.cy);
        log_min_size_once(MinSizeEvent::Clamped, || {
            format!(
                "main window: a move to {} x {} px kept at {} x {} px",
                asked.0, asked.1, clamped.0, clamped.1
            )
        });
        (position.cx, position.cy) = clamped;
    }
    result
}

/// Brings a window that is showing to the front and gives it the keyboard
/// focus, restoring it first when it is minimized (Windows doesn't focus a
/// minimized window).
pub fn bring_to_front(window: &slint::Window) {
    use slint::winit_030::WinitWindowAccessor;
    window.with_winit_window(|window| {
        if window.is_minimized() == Some(true) {
            window.set_minimized(false);
        }
        window.focus_window();
    });
}

/// muda 0.19.3's private `MENU_UPDATE_THEME`: draws a window's menu bar dark
/// (0) or light (1) and repaints its frame. Slint asks for muda ^0.19, so only
/// Cargo.lock holds the version (a test checks it). Slint sends it only when
/// Windows changes theme, so Settings > Appearance sends it too.
#[cfg(windows)]
const MUDA_MENU_BAR_THEME: u32 = 201;

/// Repaints a window's frame after its title bar turned light or dark, and
/// with `menu_bar` sets the menu bar to `dark` as well.
#[cfg(windows)]
pub fn repaint_frame(window: &slint::Window, menu_bar: bool, dark: bool) {
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, PostMessageW, SendMessageW, WM_NCACTIVATE,
    };

    window.with_winit_window(|window| {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let hwnd = HWND(handle.hwnd.get() as *mut core::ffi::c_void);
        // SAFETY: `hwnd` is this thread's live window. The menu bar message
        // goes only to the main window, whose menu bar muda subclassed; the
        // frame is redrawn by toggling the active caption and back, which
        // leaves the focus where it is.
        unsafe {
            if menu_bar {
                SendMessageW(
                    hwnd,
                    MUDA_MENU_BAR_THEME,
                    Some(WPARAM(0)),
                    Some(LPARAM(if dark { 0 } else { 1 })),
                );
                return;
            }
            let active = GetForegroundWindow() == hwnd;
            let _ = PostMessageW(
                Some(hwnd),
                WM_NCACTIVATE,
                WPARAM(usize::from(!active)),
                LPARAM(0),
            );
            let _ = PostMessageW(
                Some(hwnd),
                WM_NCACTIVATE,
                WPARAM(usize::from(active)),
                LPARAM(0),
            );
        }
    });
}

#[cfg(not(windows))]
pub fn repaint_frame(_window: &slint::Window, _menu_bar: bool, _dark: bool) {}

#[cfg(test)]
thread_local! {
    static CLOAKED: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether `set_cloaked` last hid `window`, for headless tests, where no
/// native window exists to cloak.
#[cfg(test)]
pub fn is_cloaked(window: &slint::Window) -> bool {
    let id = std::ptr::from_ref(window) as usize;
    CLOAKED.with(|cloaked| cloaked.borrow().contains(&id))
}

#[cfg(test)]
fn note_cloaked(window: &slint::Window, cloaked: bool) {
    let id = std::ptr::from_ref(window) as usize;
    CLOAKED.with(|all| {
        let mut all = all.borrow_mut();
        all.retain(|other| *other != id);
        if cloaked {
            all.push(id);
        }
    });
}

/// Hides a window from the screen while it stays shown and draws, or lets it
/// be seen again. A reopened window is cloaked until its first new frame:
/// DWM otherwise composes the frame it kept from before it was hidden.
#[cfg(windows)]
pub fn set_cloaked(window: &slint::Window, cloaked: bool) {
    #[cfg(test)]
    note_cloaked(window, cloaked);
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
    use windows::core::BOOL;

    window.with_winit_window(|window| {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let hwnd = HWND(handle.hwnd.get() as *mut core::ffi::c_void);
        let value = BOOL::from(cloaked);
        // SAFETY: `hwnd` is this thread's live window, and `value` is a
        // 4-byte BOOL that lives through the call.
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_CLOAK,
                (&raw const value).cast(),
                size_of::<BOOL>() as u32,
            )
        };
    });
}

#[cfg(not(windows))]
pub fn set_cloaked(_window: &slint::Window, _cloaked: bool) {
    #[cfg(test)]
    note_cloaked(_window, _cloaked);
}

#[cfg(test)]
thread_local! {
    static ICONED: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether `set_app_icon` ran for `window`, for headless tests.
#[cfg(test)]
pub fn has_app_icon(window: &slint::Window) -> bool {
    let id = std::ptr::from_ref(window) as usize;
    ICONED.with(|iconed| iconed.borrow().contains(&id))
}

#[cfg(test)]
fn note_app_icon(window: &slint::Window) {
    let id = std::ptr::from_ref(window) as usize;
    ICONED.with(|iconed| iconed.borrow_mut().push(id));
}

/// Gives a window the app icon (resource 1, the tile Explorer shows) in its
/// title bar and on the taskbar while it lacks either. Slint sets a window's
/// icon only once and never the big one, and Settings or Web Remote opened
/// after the About box ended with none.
#[cfg(windows)]
pub fn set_app_icon(window: &slint::Window) {
    #[cfg(test)]
    note_app_icon(window);
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::dpi::PhysicalSize;
    use slint::winit_030::winit::platform::windows::{IconExtWindows, WindowExtWindows};
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::winit::window::Icon;
    use windows::Win32::Foundation::{HWND, WPARAM};
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::WindowsAndMessaging::{
        ICON_BIG, ICON_SMALL, SM_CXSMICON, SendMessageW, WM_GETICON,
    };

    window.with_winit_window(|window| {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let hwnd = HWND(handle.hwnd.get() as *mut core::ffi::c_void);
        // SAFETY: `hwnd` is this thread's live window; WM_GETICON only reads.
        let has = |kind: u32| unsafe {
            SendMessageW(hwnd, WM_GETICON, Some(WPARAM(kind as usize)), None).0 != 0
        };
        if has(ICON_SMALL) && has(ICON_BIG) {
            return;
        }
        // SAFETY: plain queries on this thread's live window.
        let small = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForWindow(hwnd)) };
        let small = u32::try_from(small)
            .ok()
            .map(|side| PhysicalSize::new(side, side));
        if let Ok(icon) = Icon::from_resource(1, small) {
            window.set_window_icon(Some(icon));
        }
        if let Ok(icon) = Icon::from_resource(1, None) {
            window.set_taskbar_icon(Some(icon));
        }
    });
}

#[cfg(not(windows))]
pub fn set_app_icon(_window: &slint::Window) {
    #[cfg(test)]
    note_app_icon(_window);
}

/// Whether a WM_SETTINGCHANGE names `area` "ImmersiveColorSet", the one
/// Windows sends when it switches between light and dark.
#[cfg(any(windows, test))]
pub fn names_color_set(area: &[u16]) -> bool {
    area.iter().copied().eq("ImmersiveColorSet".encode_utf16())
}

/// Runs `changed` once, on the next turn of the event loop, after Windows
/// switches between light and dark, as seen by any window `follow_color_set`
/// watches. winit reports that switch only for a window that follows the
/// Windows theme, and leaves one set to Light or Dark alone.
pub fn set_on_color_set_change(changed: std::rc::Rc<dyn Fn()>) {
    COLOR_SET_CHANGED.with(|slot| *slot.borrow_mut() = Some(changed));
}

thread_local! {
    static COLOR_SET_CHANGED: std::cell::RefCell<Option<std::rc::Rc<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
    // Windows broadcasts the change to every top-level window.
    static COLOR_SET_PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Watches `window` for the light and dark switch (`set_on_color_set_change`).
/// `false` while the native window doesn't exist yet; repeating it is harmless.
#[cfg(windows)]
pub fn follow_color_set(window: &slint::Window) -> bool {
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::SetWindowSubclass;

    window
        .with_winit_window(|window| {
            let Ok(handle) = window.window_handle() else {
                return false;
            };
            let RawWindowHandle::Win32(handle) = handle.as_raw() else {
                return false;
            };
            let hwnd = HWND(handle.hwnd.get() as *mut core::ffi::c_void);
            // SAFETY: `hwnd` is this thread's live window, and the procedure
            // only reads the string WM_SETTINGCHANGE points to.
            unsafe { SetWindowSubclass(hwnd, Some(color_set_procedure), COLOR_SET_SUBCLASS, 0) }
                .as_bool()
        })
        .unwrap_or(false)
}

#[cfg(not(windows))]
pub fn follow_color_set(_window: &slint::Window) -> bool {
    false
}

#[cfg(windows)]
const COLOR_SET_SUBCLASS: usize = 0x4153_4353;

#[cfg(windows)]
unsafe extern "system" fn color_set_procedure(
    hwnd: windows::Win32::Foundation::HWND,
    message: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
    _id: usize,
    _data: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{WM_NCDESTROY, WM_SETTINGCHANGE};
    use windows::core::PCWSTR;

    if message == WM_NCDESTROY {
        // SAFETY: removes this procedure from the window being destroyed, as
        // the comctl32 subclass documentation asks.
        let _ =
            unsafe { RemoveWindowSubclass(hwnd, Some(color_set_procedure), COLOR_SET_SUBCLASS) };
    }
    // SAFETY: passes the message on unchanged, as a subclass must.
    let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    if message != WM_SETTINGCHANGE || lparam.0 == 0 {
        return result;
    }
    let area = PCWSTR(lparam.0 as *const u16);
    // SAFETY: a WM_SETTINGCHANGE `lparam` that isn't null points to the
    // NUL-terminated name of the setting area that changed.
    let color_set = names_color_set(unsafe { area.as_wide() });
    if color_set && !COLOR_SET_PENDING.replace(true) {
        slint::Timer::single_shot(std::time::Duration::ZERO, || {
            COLOR_SET_PENDING.set(false);
            let changed = COLOR_SET_CHANGED.with(|slot| slot.borrow().clone());
            if let Some(changed) = changed {
                changed();
            }
        });
    }
    result
}

#[cfg(windows)]
const SESSION_END_CLASS: windows::core::PCWSTR = windows::core::w!("AudioSyncSessionEnd");

/// Asks AudioSync in the processes `ids` to quit, through the hidden window
/// [`on_session_end`] made there (S517).
#[cfg(windows)]
pub fn ask_to_quit(ids: &[u32]) {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
    };
    use windows::core::BOOL;

    // SAFETY: called by EnumWindows below only, with `ids` behind the
    // pointer; a window that is gone by now fails each call.
    unsafe extern "system" fn ask(window: HWND, ids: LPARAM) -> BOOL {
        let (mut id, mut class) = (0, [0; 64]);
        unsafe {
            GetWindowThreadProcessId(window, Some(&raw mut id));
            let length = GetClassNameW(window, &mut class) as usize;
            if (*(ids.0 as *const &[u32])).contains(&id)
                && class[..length] == *SESSION_END_CLASS.as_wide()
            {
                let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        true.into()
    }

    // SAFETY: `ids` outlives the call, which runs `ask` on this thread.
    let _ = unsafe { EnumWindows(Some(ask), LPARAM(&raw const ids as isize)) };
}

/// Runs `ending` on this thread when Windows ends the session (sign-out,
/// shutdown or restart), which may end the process as soon as it returns.
/// Returns the hidden window that receives that message, `None` without one.
#[cfg(windows)]
pub fn on_session_end(ending: Box<dyn Fn()>) -> Option<isize> {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, RegisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW,
    };
    use windows::core::w;

    SESSION_ENDING.with(|slot| *slot.borrow_mut() = Some(ending));
    let class = WNDCLASSW {
        lpfnWndProc: Some(session_end_procedure),
        lpszClassName: SESSION_END_CLASS,
        ..Default::default()
    };
    // SAFETY: the class names a procedure and a NUL-terminated literal that
    // both live for the whole process; a second registration only fails.
    unsafe { RegisterClassW(&class) };
    // A hidden top-level window, not a message-only one: those miss the
    // end-of-session broadcast.
    // SAFETY: the class was registered above, and the window takes no
    // parent, menu or creation data.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            SESSION_END_CLASS,
            w!("AudioSync"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
    }
    .ok()?;
    Some(hwnd.0 as isize)
}

/// Runs `query` on this thread each time Windows asks whether the session
/// may end, before the window [`on_session_end`] made answers that it may.
#[cfg(windows)]
pub fn on_session_query(query: Box<dyn Fn()>) {
    SESSION_QUERY.with(|slot| *slot.borrow_mut() = Some(query));
}

#[cfg(windows)]
thread_local! {
    static SESSION_ENDING: std::cell::RefCell<Option<Box<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
    static SESSION_QUERY: std::cell::RefCell<Option<Box<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(windows)]
unsafe extern "system" fn session_end_procedure(
    hwnd: windows::Win32::Foundation::HWND,
    message: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, WM_CLOSE, WM_ENDSESSION, WM_QUERYENDSESSION,
    };

    // Windows' default would destroy this window and leave the app running.
    if message == WM_CLOSE {
        if let Some(quit) = CONSOLE_QUIT.get() {
            quit();
        }
        return LRESULT(0);
    }
    if message == WM_QUERYENDSESSION {
        SESSION_QUERY.with(|slot| {
            if let Some(query) = slot.borrow().as_ref() {
                query();
            }
        });
    }
    // A zero `wparam` means the end was called off.
    if message == WM_ENDSESSION && wparam.0 != 0 {
        let ending = SESSION_ENDING.with(|slot| slot.borrow_mut().take());
        if let Some(ending) = ending {
            ending();
        }
        return LRESULT(0);
    }
    // SAFETY: passes every other message on unchanged; WM_QUERYENDSESSION
    // then answers that the session may end.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// Runs `quit` when a Ctrl-C or Ctrl-Break reaches the process (S414), from
/// a thread Windows starts for it, and keeps the process running so the
/// quit steps can follow. A second one ends the process at once. A close
/// request to [`on_session_end`]'s window runs it too (S517).
#[cfg(windows)]
pub fn on_console_quit(quit: fn()) {
    use windows::Win32::System::Console::SetConsoleCtrlHandler;

    if CONSOLE_QUIT.set(quit).is_ok() {
        // SAFETY: the procedure is a plain function that lives for the
        // whole process.
        let _ = unsafe { SetConsoleCtrlHandler(Some(console_quit_procedure), true) };
    }
}

#[cfg(windows)]
static CONSOLE_QUIT: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

#[cfg(windows)]
static CONSOLE_QUIT_SENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(windows)]
unsafe extern "system" fn console_quit_procedure(event: u32) -> windows::core::BOOL {
    use windows::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT};

    let quit = CONSOLE_QUIT
        .get()
        .filter(|_| event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT)
        .filter(|_| !CONSOLE_QUIT_SENT.swap(true, std::sync::atomic::Ordering::Relaxed));
    match quit {
        Some(quit) => {
            quit();
            true.into()
        }
        None => false.into(),
    }
}

/// Held by a test that asks this whole process, and so every test's hidden
/// window, to quit.
#[cfg(all(test, windows))]
pub(crate) static ASKS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The quits asked for on this thread: in tests the stored quit only counts.
#[cfg(all(test, windows))]
pub(crate) fn counted_quits() -> u32 {
    thread_local! {
        static QUITS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    // Stored without registering the procedure, so a Ctrl-C still stops the test run.
    let _ = CONSOLE_QUIT.set(|| QUITS.set(QUITS.get() + 1));
    QUITS.get()
}

/// Whether the taskbar (and the notification area) is light, so the tray
/// icon picks its dark-on-light variant. A contrast theme paints the taskbar
/// in its own window background, whatever the light or dark setting says.
#[cfg(windows)]
pub fn taskbar_is_light() -> bool {
    light_taskbar(contrast_background(), uses_light_theme())
}

/// `contrast` is a contrast theme's window background as a COLORREF
/// (0x00BBGGRR) while one is on: light above mid-grey luma (Rec. 709).
#[cfg(windows)]
fn light_taskbar(contrast: Option<u32>, uses_light_theme: bool) -> bool {
    match contrast {
        Some(colorref) => {
            let [r, g, b, _] = colorref.to_le_bytes();
            2126 * u32::from(r) + 7152 * u32::from(g) + 722 * u32::from(b) > 128 * 10_000
        }
        None => uses_light_theme,
    }
}

/// The window background of the contrast theme that is on, if one is.
#[cfg(windows)]
fn contrast_background() -> Option<u32> {
    use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, GetSysColor};
    use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };

    let mut contrast = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: `contrast` is a HIGHCONTRASTW with its size set, which is what
    // SPI_GETHIGHCONTRAST writes; nothing keeps the pointer.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            Some((&raw mut contrast).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if read.is_err() || (contrast.dwFlags & HCF_HIGHCONTRASTON).0 == 0 {
        return None;
    }
    // SAFETY: GetSysColor reads a system color by index and takes no pointer.
    Some(unsafe { GetSysColor(COLOR_WINDOW) })
}

/// Whether Windows uses the light theme for the taskbar. Dark when it can't
/// be read, the Windows 11 default.
#[cfg(windows)]
fn uses_light_theme() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;

    let mut value: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: `value` and `size` are valid for writes of a DWORD, which is
    // what RRF_RT_REG_DWORD limits the result to; the key and value names
    // are NUL-terminated UTF-16 literals.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&raw mut size),
        )
    };
    status.is_ok() && value != 0
}

/// The small icon size (`SM_CXSMICON` by `SM_CYSMICON`) at the system DPI,
/// which the notification area uses: 16 px at 100% scaling, 20 at 125%, 24
/// at 150%. `None` when it can't be read, to let Windows pick.
#[cfg(windows)]
pub fn small_icon_size() -> Option<(u32, u32)> {
    use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
    use windows::Win32::UI::WindowsAndMessaging::{SM_CXSMICON, SM_CYSMICON};

    // SAFETY: both calls only read system settings.
    let (width, height) = unsafe {
        let dpi = GetDpiForSystem();
        (
            GetSystemMetricsForDpi(SM_CXSMICON, dpi),
            GetSystemMetricsForDpi(SM_CYSMICON, dpi),
        )
    };
    let width = u32::try_from(width).ok().filter(|&w| w > 0)?;
    let height = u32::try_from(height).ok().filter(|&h| h > 0)?;
    Some((width, height))
}

/// The work area (the monitor minus the taskbar) of the monitor at a point,
/// in physical pixels.
#[cfg(windows)]
pub fn work_area_at(x: f64, y: f64) -> Option<crate::placement::Bounds> {
    monitor_at(x, y).map(|(work_area, _)| work_area)
}

/// The work area of the monitor at a point (or the nearest one), in physical
/// pixels, and that monitor's scale factor (1.0 at 96 DPI).
#[cfg(windows)]
pub fn monitor_at(x: f64, y: f64) -> Option<(crate::placement::Bounds, f64)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    let point = POINT {
        x: x.round() as i32,
        y: y.round() as i32,
    };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
    // SAFETY: MonitorFromPoint takes the point by value; `info` is a valid,
    // writable MONITORINFO whose size field is set, and the DPI outputs are
    // valid, writable u32s.
    let (found, dpi) = unsafe {
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        let found = GetMonitorInfoW(monitor, &mut info);
        let dpi = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        (found, dpi)
    };
    let scale = if dpi.is_ok() && dpi_x > 0 {
        f64::from(dpi_x) / 96.0
    } else {
        1.0
    };
    let work = info.rcWork;
    found.as_bool().then(|| {
        let work_area = crate::placement::Bounds {
            x: f64::from(work.left),
            y: f64::from(work.top),
            width: f64::from(work.right - work.left),
            height: f64::from(work.bottom - work.top),
        };
        (work_area, scale)
    })
}

/// Elsewhere the window manager places windows itself.
#[cfg(not(windows))]
pub fn monitor_at(_x: f64, _y: f64) -> Option<(crate::placement::Bounds, f64)> {
    None
}

/// Whether a window whose outer frame starts at `(x, y)`, in physical
/// pixels, would show its title bar on a monitor: a saved place on a monitor
/// that is gone would open the window out of sight.
#[cfg(windows)]
pub fn is_on_a_monitor(x: i32, y: i32) -> bool {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect};

    // The left part of the title bar, where the user can grab it.
    let title_bar = RECT {
        left: x,
        top: y,
        right: x.saturating_add(200),
        bottom: y.saturating_add(40),
    };
    // SAFETY: MonitorFromRect only reads the rectangle.
    let monitor = unsafe { MonitorFromRect(&title_bar, MONITOR_DEFAULTTONULL) };
    !monitor.is_invalid()
}

/// Elsewhere the window manager places windows itself.
#[cfg(not(windows))]
pub fn is_on_a_monitor(_x: i32, _y: i32) -> bool {
    false
}

/// Runs `ending` on the event loop's thread when SIGTERM or SIGINT arrives
/// (S351), never inside the signal handler, then exits with 128 plus the
/// signal's number. A second one gets the default and ends the process.
#[cfg(target_os = "linux")]
pub fn on_exit_signal(ending: Box<dyn Fn()>) {
    keep_exit_signal_ending(ending);
    let mut pipe = [0; 2];
    // SAFETY: `pipe` has room for the two descriptors pipe2 writes.
    if unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return;
    }
    EXIT_SIGNAL_PIPE.store(pipe[1], std::sync::atomic::Ordering::Relaxed);
    let reader = pipe[0];
    let waiting = std::thread::Builder::new()
        .name("exit signal".to_owned())
        .spawn(move || {
            let mut signal = 0u8;
            // SAFETY: reads at most one byte into `signal`.
            if unsafe { libc::read(reader, (&raw mut signal).cast(), 1) } == 1 {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(status) = end_at_exit_signal(i32::from(signal)) {
                        std::process::exit(status);
                    }
                });
            }
        });
    if waiting.is_err() {
        return;
    }
    let handler = exit_signal_handler as extern "C" fn(libc::c_int);
    for signal in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: an all-zero sigaction is valid, sigemptyset fills its
        // mask, and the handler lives for the whole process.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = handler as libc::sighandler_t;
            action.sa_flags = libc::SA_RESETHAND | libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

#[cfg(target_os = "linux")]
static EXIT_SIGNAL_PIPE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

#[cfg(target_os = "linux")]
extern "C" fn exit_signal_handler(signal: libc::c_int) {
    // Only async-signal-safe calls, and errno goes back as the interrupted code left it.
    // SAFETY: errno is this thread's, and `byte` is valid for the one-byte write.
    unsafe {
        let errno = *libc::__errno_location();
        let byte = signal as u8;
        libc::write(
            EXIT_SIGNAL_PIPE.load(std::sync::atomic::Ordering::Relaxed),
            (&raw const byte).cast(),
            1,
        );
        *libc::__errno_location() = errno;
    }
}

#[cfg(any(target_os = "linux", test))]
thread_local! {
    static EXIT_SIGNAL_ENDING: std::cell::RefCell<Option<Box<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Keeps, on the event loop's thread, the quit steps an exit signal runs.
#[cfg(any(target_os = "linux", test))]
pub fn keep_exit_signal_ending(ending: Box<dyn Fn()>) {
    EXIT_SIGNAL_ENDING.with(|slot| *slot.borrow_mut() = Some(ending));
}

/// On the event loop's thread: runs the kept quit steps once and returns
/// the exit status for `signal`, the Mac's (S111); `None` once they ran.
#[cfg(any(target_os = "linux", test))]
pub fn end_at_exit_signal(signal: i32) -> Option<i32> {
    let ending = EXIT_SIGNAL_ENDING.with(|slot| slot.borrow_mut().take())?;
    ending();
    Some(128 + signal)
}

#[cfg(test)]
mod tests {
    /// A contrast theme picks the tray icon by its window background, not by
    /// the light or dark setting under it: the light icon on a black
    /// taskbar, the dark one on a white taskbar.
    // covers: S440
    #[cfg(windows)]
    #[test]
    fn a_contrast_theme_picks_the_tray_icon_by_its_background() {
        use super::light_taskbar;
        assert!(!light_taskbar(Some(0x0000_0000), true), "black taskbar");
        assert!(light_taskbar(Some(0x00ff_ffff), false), "white taskbar");
        assert!(!light_taskbar(Some(0x0020_1a1c), true), "Night sky");
        assert!(light_taskbar(None, true) && !light_taskbar(None, false));
    }

    use super::*;

    #[test]
    fn linux_motion_stays_on_unless_the_desktop_turns_it_off() {
        assert!(animations_read(None), "missing or unreadable key");
        assert!(animations_read(Some(true)));
        assert!(!animations_read(Some(false)));
    }

    #[test]
    fn a_screen_reader_counts_only_when_windows_reports_it() {
        assert!(screen_reader_read(true, true));
        assert!(!screen_reader_read(true, false));
        assert!(!screen_reader_read(false, true));
        assert!(!screen_reader_read(false, false));
    }

    #[cfg(target_os = "linux")]
    struct A11yStatus;

    #[cfg(target_os = "linux")]
    #[zbus::interface(name = "org.a11y.Status")]
    impl A11yStatus {
        #[zbus(property)]
        fn screen_reader_enabled(&self) -> bool {
            true
        }
    }

    /// Orca sets AT-SPI's ScreenReaderEnabled, which Linux reads as Windows
    /// reads Narrator. The read is tested on its own, since view tests install
    /// the window's hook and share the cached read. Run under
    /// `dbus-run-session`, which gives a private bus.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_screen_reader_counts_on_linux_when_at_spi_reports_it() {
        let _bus = zbus::blocking::connection::Builder::session()
            .expect("a session bus: run the tests under dbus-run-session")
            .name("org.a11y.Bus")
            .unwrap()
            .serve_at("/org/a11y/bus", A11yStatus)
            .unwrap()
            .build()
            .expect("the fake AT-SPI status is on the bus");
        assert!(at_spi_screen_reader());
    }

    #[test]
    fn the_double_click_time_follows_windows_within_its_range() {
        assert_eq!(double_click_or_default(500), 500);
        assert_eq!(double_click_or_default(200), 200);
        assert_eq!(double_click_or_default(900), 900);
        assert_eq!(double_click_or_default(0), DEFAULT_DOUBLE_CLICK_MS);
        assert_eq!(double_click_or_default(60_000), 5000);
        assert!((1..=5000).contains(&double_click_ms()));
    }

    #[test]
    fn the_smallest_outer_size_scales_the_inner_minimum_and_adds_the_frame() {
        // 776 x 440 at 150 %, with a 16 x 59 pixel frame and menu bar.
        assert_eq!(min_track_size((776.0, 440.0), 144, (16, 59)), (1180, 719));
        assert_eq!(min_track_size((776.0, 440.0), 96, (0, 0)), (776, 440));
        // A fraction of a pixel rounds up, so the inner size never falls short.
        assert_eq!(min_track_size((101.0, 101.0), 120, (0, 0)), (127, 127));
    }

    #[test]
    fn a_move_past_the_screen_stops_at_the_largest_size_windows_allows() {
        let min = (876, 499);
        let max = (1946, 1106);
        assert_eq!(held_size((996, 1400), min, max), (996, 1106));
        assert_eq!(held_size((996, 32767), min, max), (996, 1106));
        assert_eq!(held_size((4000, 739), min, max), (1946, 739));
        assert_eq!(held_size((996, 739), min, max), (996, 739));
        assert_eq!(held_size((286, 193), min, max), (876, 499));
        // A screen shorter than the minimum: the minimum still holds.
        assert_eq!(held_size((996, 1400), (876, 1200), max), (996, 1200));
    }

    #[test]
    fn the_largest_size_takes_the_bigger_metric_and_none_when_both_are_unread() {
        // A 100 % window next to a 150 % primary: the DPI metric shrinks to 2/3.
        assert_eq!(largest_track_size(3860, 2573), 3860);
        assert_eq!(largest_track_size(1946, 2919), 2919);
        assert_eq!(largest_track_size(0, 1106), 1106);
        assert_eq!(largest_track_size(1106, 0), 1106);
        assert_eq!(largest_track_size(0, 0), i32::MAX);
        let min = (876, 499);
        let largest = (largest_track_size(0, 0), largest_track_size(0, 0));
        assert_eq!(held_size((996, 1400), min, largest), (996, 1400));
    }

    #[test]
    fn only_the_color_set_area_counts_as_a_theme_switch() {
        let wide = |text: &str| text.encode_utf16().collect::<Vec<u16>>();
        assert!(names_color_set(&wide("ImmersiveColorSet")));
        assert!(!names_color_set(&wide("immersivecolorset")));
        assert!(!names_color_set(&wide("ImmersiveColorSetX")));
        assert!(!names_color_set(&wide("Environment")));
        assert!(!names_color_set(&[]));
    }

    // covers: S517
    #[cfg(windows)]
    #[test]
    fn a_process_asked_to_quit_gets_one_close_request() {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
        };

        let _alone = ASKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(counted_quits(), 0);
        let window = on_session_end(Box::new(|| {})).expect("the hidden window");
        let hwnd = HWND(window as *mut core::ffi::c_void);
        ask_to_quit(&[]);
        ask_to_quit(&[std::process::id()]);
        let mut message = MSG::default();
        // SAFETY: the window belongs to this thread, which handles its messages here.
        unsafe {
            while PeekMessageW(&mut message, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
            let _ = DestroyWindow(hwnd);
        }
        assert_eq!(counted_quits(), 1);
    }

    // covers: S212
    #[cfg(windows)]
    #[test]
    fn the_end_of_a_windows_session_runs_its_handler_once_and_never_holds_it_up() {
        use std::cell::Cell;
        use std::rc::Rc;
        use windows::Win32::Foundation::{HWND, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            DestroyWindow, GA_PARENT, GetAncestor, GetDesktopWindow, SendMessageW, WM_ENDSESSION,
            WM_QUERYENDSESSION,
        };

        let runs = Rc::new(Cell::new(0));
        let counted = runs.clone();
        let window = on_session_end(Box::new(move || counted.set(counted.get() + 1)))
            .expect("the hidden window");
        let hwnd = HWND(window as *mut core::ffi::c_void);
        // SAFETY: the window belongs to this thread, so each SendMessageW
        // runs its procedure right here.
        unsafe {
            // A message-only window, which the broadcast misses, has the message root as parent.
            assert_eq!(GetAncestor(hwnd, GA_PARENT), GetDesktopWindow());
            let query = SendMessageW(hwnd, WM_QUERYENDSESSION, None, None);
            assert_ne!(query.0, 0, "the session may end");
            SendMessageW(hwnd, WM_ENDSESSION, Some(WPARAM(0)), None);
            assert_eq!(runs.get(), 0, "an end that was called off runs nothing");
            SendMessageW(hwnd, WM_ENDSESSION, Some(WPARAM(1)), None);
            assert_eq!(runs.get(), 1);
            let _ = DestroyWindow(hwnd);
        }
    }

    // covers: S414
    #[cfg(windows)]
    #[test]
    fn ctrl_c_or_ctrl_break_ends_the_event_loop_as_quit_does_and_keeps_the_process() {
        use std::sync::atomic::Ordering;
        use windows::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_LOGOFF_EVENT};

        assert_eq!(counted_quits(), 0);
        for event in [CTRL_C_EVENT, CTRL_BREAK_EVENT] {
            CONSOLE_QUIT_SENT.store(false, Ordering::Relaxed);
            // SAFETY: the procedure only calls the counted quit.
            let handled = unsafe { console_quit_procedure(event) };
            assert!(
                handled.as_bool(),
                "Windows' default would end the process before the fades"
            );
            // SAFETY: as above.
            let again = unsafe { console_quit_procedure(CTRL_C_EVENT) };
            assert!(!again.as_bool(), "a second one ends the process at once");
        }
        assert_eq!(
            counted_quits(),
            2,
            "each first one ends the event loop, as Quit does"
        );
        CONSOLE_QUIT_SENT.store(false, Ordering::Relaxed);
        // SAFETY: as above.
        let logoff = unsafe { console_quit_procedure(CTRL_LOGOFF_EVENT) };
        assert!(!logoff.as_bool(), "the session's end has its own handler");
        assert_eq!(counted_quits(), 2);
    }

    #[test]
    fn the_minimum_survives_the_subclass_round_trip() {
        let min = crate::settings::MIN_WINDOW;
        assert_eq!(unpack_min_size(pack_min_size(min)), min);
        assert_eq!(
            unpack_min_size(pack_min_size((0.0, 65_535.0))),
            (0.0, 65_535.0)
        );
    }

    #[test]
    fn the_clock_follows_the_local_offset_across_midnight() {
        assert_eq!(clock_at(0, 0), "00.00");
        assert_eq!(clock_at(86_399, 0), "23.59");
        assert_eq!(clock_at(16 * 3600 + 40 * 60, 7 * 3600), "23.40");
        assert_eq!(clock_at(20 * 3600, 7 * 3600), "03.00");
        assert_eq!(clock_at(3600, -2 * 3600), "23.00");
        assert_eq!(clock_at(0, 5 * 3600 + 30 * 60), "05.30");
    }

    #[test]
    fn the_log_gives_the_local_date_seconds_and_offset_in_a_fixed_form() {
        assert_eq!(log_clock_at(0, 0), "1970-01-01 00:00:00 +00:00");
        assert_eq!(
            log_clock_at(1_794_935_045, 7 * 3600),
            "2026-11-18 00:04:05 +07:00"
        );
        assert_eq!(
            log_clock_at(951_782_400 - 1, -(3 * 3600 + 30 * 60)),
            "2000-02-28 20:29:59 -03:30"
        );
        assert_eq!(
            log_clock_at(951_782_400, 5 * 3600 + 45 * 60),
            "2000-02-29 05:45:00 +05:45"
        );
    }

    #[test]
    fn civil_seconds_counts_from_the_unix_epoch() {
        assert_eq!(civil_seconds(1970, 1, 1, 0, 0, 0), 0);
        assert_eq!(civil_seconds(2000, 2, 29, 0, 0, 0), 951_782_400);
        assert_eq!(civil_seconds(2026, 11, 17, 17, 4, 5), 1_794_935_045);
        assert_eq!(civil_seconds(1969, 12, 31, 23, 59, 59), -1);
    }

    // covers: S170
    #[test]
    fn the_log_names_the_host_it_runs_on() {
        assert_eq!(host_name("linux"), "Linux");
        assert_eq!(host_name("windows"), "Windows");
    }

    #[test]
    fn the_computer_name_comes_from_the_hostname_file_without_the_variable() {
        assert_eq!(
            computer_name_from(Some("studio-pc\n"), None).as_deref(),
            Some("studio-pc")
        );
        assert_eq!(
            computer_name_from(Some("  \n"), Some("from-env".to_owned())).as_deref(),
            Some("from-env")
        );
        assert_eq!(computer_name_from(Some(""), None), None);
        assert_eq!(computer_name_from(None, None), None);
    }

    // covers: S170
    #[test]
    fn the_linux_summary_gives_the_os_version_and_local_time() {
        let os_release =
            "NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\nVERSION_ID=\"24.04\"\n";
        assert_eq!(
            linux_summary(
                Some(os_release),
                Some("6.8.0-45-generic\n"),
                "x86_64",
                "21.40"
            ),
            "Ubuntu 24.04.1 LTS, kernel 6.8.0-45-generic, x86_64, local time 21.40"
        );
        assert_eq!(
            linux_summary(Some("PRETTY_NAME='Arch Linux'\n"), None, "x86_64", "08.00"),
            "Arch Linux, version unknown, x86_64, local time 08.00"
        );
        assert_eq!(
            linux_summary(None, None, "aarch64", "07.05"),
            "Linux, version unknown, aarch64, local time 07.05"
        );
    }
}
