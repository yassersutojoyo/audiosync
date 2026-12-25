//! The WASAPI driver: process loopback and input device capture, one render
//! stream per output, endpoint listing and notifications, the process
//! snapshot, the read-only endpoint snapshot of the double-audio check,
//! each output's own volume and mute (read, followed, and set only by the
//! fix the user clicks), and the calibration's recording of the default
//! input device.
//!
//! Each audio thread initializes COM in the multithreaded apartment and makes
//! its own COM objects; only endpoint IDs, the ring's reader and writer, and
//! atomics cross threads. Calls from the UI thread (listing endpoints,
//! sessions and processes) use COM in whatever apartment that thread has.

mod app_output;
mod com;
mod default_output;
mod devices;
mod endpoint;
mod loopback;
mod media;
mod media_sessions;
mod microphone;
pub(crate) mod power;
mod processes;
mod routing;
mod sessions;
mod vb_cable;
mod volume;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use audiosync_core::eq::EqProcessor;
use audiosync_core::policy::system_volume::{Level, Lower};
use audiosync_core::reader::Reader;
use audiosync_core::render::RendererControl;
use audiosync_core::ring::RingWriter;
use audiosync_core::volume::SharedGain;

use super::backend::BackendError;
use super::calibration::{Microphone, MicrophoneError};
use super::capture::{CaptureTarget, Feeds, NameReader};
use super::controller::{Controller, Driver, MasterReading, PowerNotice, VolumeChange};
use super::outputs::{Endpoint, EndpointReading, Listing, RenderFormat};
use super::process::ProcessTable;
use super::routing::{EndpointAudio, EndpointVolume};
use crate::debug_log::DebugLog;

pub use app_output::WasapiAppOutputs;
pub use default_output::WasapiDefaults;
#[cfg_attr(test, allow(unused_imports))]
pub use devices::on_outputs_changed;
pub use media_sessions::read_media_sessions;
pub use processes::{
    RunningCopy, app_path, parent_executable, reach_other_accounts, running_copies,
};
#[cfg_attr(test, allow(unused_imports))]
pub use sessions::on_new_session;
pub use vb_cable::{
    WindowsPlatform as VbCablePlatform, add_for_installer, kept_file, kept_on_disk, restore_kept,
};
#[cfg_attr(test, allow(unused_imports))]
pub use volume::on_volume_change;

/// The platform calls of the Windows backend.
pub struct WasapiDriver {
    watcher: devices::DeviceWatcher,
    /// The thread that reads, follows and sets the outputs' own volumes,
    /// from the first call on.
    volumes: volume::Volumes,
    /// The outputs' format reads, none waiting on another that hangs.
    formats: endpoint::FormatReads,
    own_pid: u32,
    power: power::PowerWatch,
    /// New audio sessions, when the watcher could start.
    sessions: Option<sessions::SessionWatcher>,
}

impl WasapiDriver {
    /// Starts watching the render endpoints.
    pub fn new() -> Result<WasapiDriver, BackendError> {
        Ok(WasapiDriver {
            watcher: devices::DeviceWatcher::start()?,
            volumes: volume::Volumes::default(),
            formats: endpoint::FormatReads::default(),
            own_pid: std::process::id(),
            power: power::PowerWatch::start(),
            sessions: sessions::SessionWatcher::start().ok(),
        })
    }
}

impl Driver for WasapiDriver {
    type Capture = loopback::LoopbackCapture;
    type Renderer = endpoint::EndpointRenderer;

    fn own_pid(&self) -> u32 {
        self.own_pid
    }

    fn processes(&mut self) -> Result<ProcessTable, BackendError> {
        processes::snapshot()
    }

    fn session_pids(&mut self) -> Result<Vec<u32>, BackendError> {
        processes::audio_session_pids()
    }

    fn window_pids(&mut self) -> Option<Vec<u32>> {
        Some(processes::window_pids())
    }

    fn app_name_reader(&self) -> NameReader {
        Arc::new(processes::app_name)
    }

    fn app_path_reader(&self) -> NameReader {
        Arc::new(processes::app_path)
    }

    fn outputs(&mut self) -> Result<Listing, BackendError> {
        devices::render_endpoints()
    }

    fn outputs_changed(&mut self) -> bool {
        self.watcher.take_changed()
    }

    fn format_notices(&mut self) -> Vec<String> {
        self.watcher.take_format_changes()
    }

    fn power_notices(&mut self) -> Vec<PowerNotice> {
        self.power.take()
    }

    fn awake_clock(&self) -> Duration {
        power::awake_clock()
    }

    fn output_format(&mut self, id: &str) -> Result<RenderFormat, BackendError> {
        self.formats.current(id)
    }

    fn inputs(&mut self) -> Result<Vec<EndpointReading>, BackendError> {
        devices::capture_endpoints()
    }

    fn endpoint_audio(&mut self) -> Result<Vec<EndpointAudio>, BackendError> {
        routing::endpoint_audio()
    }

    fn listening_pids(&mut self) -> Result<Vec<u32>, BackendError> {
        routing::listening_pids()
    }

    fn new_audio_sessions(&mut self) -> bool {
        self.sessions
            .as_ref()
            .is_some_and(sessions::SessionWatcher::take_created)
    }

    fn watch_endpoint_volume(&mut self, id: &str) -> Result<(), BackendError> {
        self.volumes.watcher()?.watch(id)
    }

    fn unwatch_endpoint_volume(&mut self, id: &str) {
        if let Some(watcher) = self.volumes.running() {
            watcher.unwatch(id);
        }
    }

    fn endpoint_volume_changes(&mut self) -> Vec<VolumeChange> {
        self.volumes
            .running()
            .map(|watcher| watcher.take_changed())
            .unwrap_or_default()
    }

    fn endpoint_volume(&mut self, id: &str) -> Result<EndpointVolume, BackendError> {
        self.volumes.watcher()?.read(id)
    }

    fn set_endpoint_level(&mut self, id: &str, level: f32) -> Result<(), BackendError> {
        self.volumes.watcher()?.set_level(id, level)
    }

    fn set_endpoint_db(&mut self, id: &str, db: f64) -> Result<(), BackendError> {
        self.volumes.watcher()?.set_db(id, db)
    }

    fn set_endpoint_mute(&mut self, id: &str, muted: bool) -> Result<(), BackendError> {
        self.volumes.watcher()?.set_mute(id, muted)
    }

    fn master_reading(&mut self, id: &str) -> Result<MasterReading, BackendError> {
        self.volumes.watcher()?.read_master(id)
    }

    fn lower_endpoint(
        &mut self,
        id: &str,
        lower: Lower,
        _found: Level,
    ) -> Result<Level, BackendError> {
        self.volumes.watcher()?.lower(id, lower)
    }

    fn start_capture(
        &mut self,
        target: CaptureTarget,
        writer: RingWriter,
        equalizer: EqProcessor,
        feeds: Feeds,
    ) -> Result<loopback::LoopbackCapture, BackendError> {
        loopback::start(target, writer, equalizer, feeds)
    }

    fn start_renderer(
        &mut self,
        endpoint: &Endpoint,
        reader: Reader,
        control: RendererControl,
        gain: Arc<SharedGain>,
    ) -> Result<endpoint::EndpointRenderer, BackendError> {
        endpoint::start(&endpoint.id, reader, control, gain)
    }

    fn open_microphone(&mut self, seconds: f64) -> Result<Box<dyn Microphone>, MicrophoneError> {
        Ok(Box::new(microphone::open(seconds)?))
    }
}

/// The Windows audio backend.
pub type WasapiBackend = Controller<WasapiDriver>;

/// Opens the Windows audio backend, stopped.
pub fn open() -> Result<WasapiBackend, BackendError> {
    Ok(Controller::with_driver(WasapiDriver::new()?))
}

/// Registers the calling thread as a Pro Audio task for as long as the
/// returned value lives (engine spec S323): the AirPlay sender's driver
/// thread, which at normal priority woke more than 5 ms late on about 0.1% of
/// packets on a busy PC. A refusal is logged once per run.
pub fn pro_audio_thread() -> Box<dyn std::any::Any> {
    static NOTED: AtomicBool = AtomicBool::new(false);
    let task = com::ProAudioTask::join();
    if let Some(line) = refusal_note(task.is_some(), &NOTED) {
        // The setup runs on the driver thread, which has no handle on the
        // app's log, so it appends through one of its own.
        let log = DebugLog::appending_from_env();
        log.log(|| line.to_owned());
        log.flush(Duration::from_secs(1));
    }
    Box::new(task)
}

/// The debug line for a refused Pro Audio registration, the first time only.
fn refusal_note(joined: bool, noted: &AtomicBool) -> Option<&'static str> {
    if joined || noted.swap(true, Ordering::Relaxed) {
        return None;
    }
    Some("AirPlay driver thread: MMCSS refused the Pro Audio task; it runs at normal priority")
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: S323
    #[test]
    fn a_refused_pro_audio_registration_is_noted_once() {
        let noted = AtomicBool::new(false);
        assert_eq!(refusal_note(true, &noted), None);
        assert!(refusal_note(false, &noted).is_some());
        assert_eq!(refusal_note(false, &noted), None);
    }
}
