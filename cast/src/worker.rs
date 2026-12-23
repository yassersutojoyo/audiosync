//! Threads whose work may panic (a bug) without leaving a device waiting.

use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::thread::{self, JoinHandle};

/// Starts the thread `name` running `body`. A panic in `body` ends only this
/// thread, which then runs `on_panic` to report what a failure of its work
/// would.
pub(crate) fn spawn(
    name: &str,
    body: impl FnOnce() + Send + 'static,
    on_panic: impl FnOnce() + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new().name(name.to_owned()).spawn(move || {
        if panic::catch_unwind(AssertUnwindSafe(body)).is_err() {
            on_panic();
        }
    })
}

/// Starts a thread the live stream waits on, as [`spawn`] does, at the
/// priority the system gives audio work (C144).
pub(crate) fn spawn_audio(
    name: &str,
    body: impl FnOnce() + Send + 'static,
    on_panic: impl FnOnce() + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    spawn(name, move || at_audio_priority(body), on_panic)
}

/// Runs `body` with this thread raised where the system lets an app do it; a
/// refusal leaves the priority as it was.
fn at_audio_priority<T>(body: impl FnOnce() -> T) -> T {
    #[cfg(target_os = "macos")]
    {
        /// `QOS_CLASS_USER_INTERACTIVE` of `sys/qos.h`.
        const USER_INTERACTIVE: u32 = 0x21;
        unsafe extern "C" {
            fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
        }
        // SAFETY: changes only this thread's own class, which ends with it.
        unsafe { pthread_set_qos_class_self_np(USER_INTERACTIVE, 0) };
    }
    #[cfg(windows)]
    let _task = mmcss::ProAudioTask::join();
    body()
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
mod tests {
    // covers: C144
    #[cfg(target_os = "macos")]
    #[test]
    fn a_stream_thread_runs_in_the_user_interactive_class() {
        unsafe extern "C" {
            fn qos_class_self() -> u32;
        }
        // SAFETY: reads this thread's own class.
        let class = super::at_audio_priority(|| unsafe { qos_class_self() });
        assert_eq!(class, 0x21);
    }

    // covers: C144
    #[cfg(windows)]
    #[test]
    fn windows_takes_a_stream_thread_as_a_pro_audio_task() {
        assert!(super::mmcss::ProAudioTask::join().is_some());
    }
}
