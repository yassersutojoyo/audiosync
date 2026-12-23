//! What differs between the systems the app runs on, behind one face for
//! `main`: [`start`] opens the audio backend and what feeds it, [`Instance`]
//! is the single-instance lock and [`create_tray`] the notification-area
//! icon. The data folder's base, the pairing file's sealer, the computer's
//! name and the notice clock come from here too. `windows` is the Windows 11
//! app; `linux` is the PipeWire backend, with the instance lock, the sealer
//! and the data folder's base from `xdg`; `other` is the UI-only build on
//! hosts without a backend yet.

pub mod app_icon;
#[cfg(any(windows, target_os = "linux"))]
mod claim;
#[cfg(any(target_os = "linux", test))]
mod desktop_entry;
#[cfg(os_backend)]
mod engine;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(windows))]
mod other;
#[cfg(target_os = "linux")]
mod status_notifier;
#[cfg(any(target_os = "linux", test))]
mod tray_watch;
#[cfg(windows)]
mod windows;
#[cfg(target_os = "linux")]
pub mod xdg;

#[cfg(target_os = "linux")]
use self::linux as imp;
#[cfg(not(any(windows, target_os = "linux")))]
use self::other as imp;
#[cfg(windows)]
use self::windows as imp;

#[cfg(windows)]
pub use engine::restore_records;
#[cfg(os_backend)]
pub use imp::data_base;
#[cfg(target_os = "linux")]
pub use imp::main_window_used;
#[cfg(feature = "mock-backend")]
pub use imp::start_with;
pub use imp::{
    Instance, Media, claim_instance, computer_name, create_tray, log_time, notice_time, sealer,
    start,
};

/// What [`start`] opened.
pub struct Started {
    /// What the windows show and drive.
    pub backend: crate::view::Engine,
    /// What the backend hands the app once its windows exist.
    pub media: Media,
}
