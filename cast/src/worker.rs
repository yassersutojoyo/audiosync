//! Threads whose work may panic (a bug) without leaving a device waiting.

use std::io;
use std::panic::{self, AssertUnwindSafe};
#[cfg(not(any(windows, target_os = "macos")))]
use std::sync::OnceLock;
use std::thread::{self, JoinHandle};

/// How the host raises the calling thread where an app may not do it by
/// itself, as on Linux (C144).
#[cfg(not(any(windows, target_os = "macos")))]
static RAISE: OnceLock<fn()> = OnceLock::new();

/// Sets how the threads of every later stream ask for audio priority (C144).
/// `raise` runs on the thread itself and must not wait; a refusal is the
/// host's to log. False when a way was set before, which stays.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn raise_threads_with(raise: fn()) -> bool {
    RAISE.set(raise).is_ok()
}

/// Starts the thread `name` running `body`. A panic in `body` ends only this
/// thread, which then runs `on_panic` to report what a failure of its work
/// would.
pub(crate) fn spawn(
    name: &str,
    body: impl FnOnce() + Send + 'static,
    on_panic: impl FnOnce() + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    #[cfg(test)]
    let refuse = REFUSE.get();
    thread::Builder::new().name(name.to_owned()).spawn(move || {
        #[cfg(test)]
        REFUSE.set(refuse);
        if panic::catch_unwind(AssertUnwindSafe(body)).is_err() {
            on_panic();
        }
    })
}

/// Starts a thread the live stream waits on, as [`spawn`] does, at the
/// priority the system gives audio work (C144). When the system refuses,
/// `refused` runs first and the thread stays at normal priority.
pub(crate) fn spawn_audio(
    name: &str,
    body: impl FnOnce() + Send + 'static,
    refused: impl FnOnce() + Send + 'static,
    on_panic: impl FnOnce() + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    spawn(name, move || at_audio_priority(body, refused), on_panic)
}

fn at_audio_priority(body: impl FnOnce(), refused: impl FnOnce()) {
    #[cfg(target_os = "macos")]
    let raised = {
        /// `QOS_CLASS_USER_INTERACTIVE` of `sys/qos.h`.
        const USER_INTERACTIVE: u32 = 0x21;
        unsafe extern "C" {
            fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
        }
        // SAFETY: changes only this thread's own class, which ends with it.
        unsafe { pthread_set_qos_class_self_np(USER_INTERACTIVE, 0) == 0 }
    };
    #[cfg(windows)]
    let task = mmcss::ProAudioTask::join();
    #[cfg(windows)]
    let raised = task.is_some();
    // The answer comes later, to the host, which logs a refusal.
    #[cfg(not(any(windows, target_os = "macos")))]
    let raised = {
        if let Some(raise) = RAISE.get() {
            raise();
        }
        true
    };
    #[cfg(test)]
    let raised = raised && !REFUSE.get();
    #[cfg(test)]
    RAISED.set(raised);
    if !raised {
        refused();
    }
    body();
}

#[cfg(windows)]
mod mmcss {
    use std::ffi::c_void;

    #[link(name = "avrt", kind = "raw-dylib")]
    unsafe extern "system" {
        fn AvSetMmThreadCharacteristicsW(task: *const u16, index: *mut u32) -> *mut c_void;
        fn AvRevertMmThreadCharacteristics(task: *mut c_void) -> i32;
    }

    /// This thread's registration as a "Pro Audio" task, undone on drop.
    pub(super) struct ProAudioTask(*mut c_void);

    impl ProAudioTask {
        /// `None` when Windows refuses.
        pub(super) fn join() -> Option<ProAudioTask> {
            let name: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
            let mut index = 0;
            // SAFETY: a zero-terminated name and a local, both alive here.
            let task = unsafe { AvSetMmThreadCharacteristicsW(name.as_ptr(), &mut index) };
            (!task.is_null()).then_some(ProAudioTask(task))
        }
    }

    impl Drop for ProAudioTask {
        fn drop(&mut self) {
            // SAFETY: the registration this thread made in `join`.
            unsafe { AvRevertMmThreadCharacteristics(self.0) };
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Whether the threads this one starts, and theirs, are refused the raise.
    pub(crate) static REFUSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static RAISED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Set by the test's own [`raise_threads_with`].
    #[cfg(not(any(windows, target_os = "macos")))]
    pub(crate) static ASKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this thread runs at the priority of audio work, as the system
/// itself says on the Mac and Windows; on Linux, whether the host was asked.
#[cfg(test)]
pub(crate) fn raised() -> bool {
    #[cfg(target_os = "macos")]
    let read = {
        unsafe extern "C" {
            fn qos_class_self() -> u32;
        }
        // SAFETY: reads this thread's own class; 0x21 is user-interactive.
        unsafe { qos_class_self() == 0x21 }
    };
    #[cfg(windows)]
    let read = {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
        // SAFETY: reads this thread's own priority; a new thread's is 0.
        unsafe { GetThreadPriority(GetCurrentThread()) > 0 }
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let read = ASKED.get();
    RAISED.get() && read
}
