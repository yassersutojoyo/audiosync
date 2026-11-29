//! Render and capture endpoints: listing them, and noticing when they
//! change.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use windows::Win32::Devices::FunctionDiscovery::{
    PKEY_Device_EnumeratorName, PKEY_Device_FriendlyName, PKEY_DeviceInterface_FriendlyName,
};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    DEVICE_STATE, DEVICE_STATE_ACTIVE, EDataFlow, ERole, IAudioClient, IDeviceTopology, IMMDevice,
    IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl, IPart,
    MMDeviceEnumerator, PKEY_AudioEndpoint_FormFactor, PKEY_AudioEndpoint_JackSubType,
    PKEY_AudioEndpoint_PhysicalSpeakers, PKEY_AudioEngine_DeviceFormat, PKEY_AudioEngine_OEMFormat,
    eCapture, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::{
    IKsControl, KSDATAFORMAT_TYPE_AUDIO, KSDATARANGE_AUDIO, KSIDENTIFIER, KSIDENTIFIER_0_0,
    KSNODETYPE_DISPLAYPORT_INTERFACE, KSP_PIN, KSPROPERTY_PIN_DATARANGES, KSPROPERTY_TYPE_GET,
    KSPROPSETID_Pin,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, STGM_READ};
use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
use windows::Win32::System::Variant::{VT_BLOB, VT_BOOL, VT_LPWSTR, VT_UI4};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::core::{GUID, Interface, PCWSTR};
use windows_core::implement;

use super::com::{
    Apartment, ComMemory, Event, READY_TIMEOUT, Ready, StuckThreads, WINDOWS_AUDIO, Worker,
    spawn_worker_within, system_error, take_com_string,
};
use crate::audio::backend::BackendError;
use crate::audio::outputs::{EndpointProperties, EndpointReading, Listing, list_endpoints};

/// The device enumerator. COM must be initialized on the calling thread.
pub(super) fn enumerator() -> Result<IMMDeviceEnumerator, BackendError> {
    // SAFETY: creates an in-process COM object; the caller initialized COM.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(|error| system_error("CoCreateInstance(MMDeviceEnumerator)", &error))
}

/// The active render endpoints (Bluetooth ones included while connected),
/// by ID, without the Bluetooth hands-free ones, and notes for the log on
/// what was left out and why (see [`list_endpoints`]).
///
/// Windows can leave a hands-free endpoint out of the enumeration itself
/// (seen with the one a PC gets for a phone whose calls it handles: active,
/// and found by its ID, yet not enumerated), but a connected headset's
/// hands-free endpoint is enumerated next to its stereo one.
pub(super) fn render_endpoints() -> Result<Listing, BackendError> {
    let _apartment = Apartment::enter()?;
    let enumerator = enumerator()?;
    // SAFETY: calls on a live enumerator; no default output is an error,
    // which leaves `default_id` empty.
    let default_id = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
        .ok()
        .and_then(|device| device_id(&device).ok());
    let readings = active_endpoints(&enumerator, eRender)?;
    Ok(list_endpoints(readings, default_id.as_deref()))
}

/// The active capture endpoints (input devices), as Windows describes them,
/// for the source list (`crate::audio::capture::input_sources`).
pub(super) fn capture_endpoints() -> Result<Vec<EndpointReading>, BackendError> {
    let _apartment = Apartment::enter()?;
    active_endpoints(&enumerator()?, eCapture)
}

/// What can be read about each active endpoint of `flow`, in Windows' order.
fn active_endpoints(
    enumerator: &IMMDeviceEnumerator,
    flow: EDataFlow,
) -> Result<Vec<EndpointReading>, BackendError> {
    // SAFETY: a call on a live enumerator.
    let devices = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }
        .map_err(|error| system_error("IMMDeviceEnumerator::EnumAudioEndpoints", &error))?;
    // SAFETY: a call on the live collection.
    let count = unsafe { devices.GetCount() }
        .map_err(|error| system_error("IMMDeviceCollection::GetCount", &error))?;
    let readings = (0..count)
        .map(|index| {
            // SAFETY: an index below the count; a device that fails is
            // noted and left out.
            match unsafe { devices.Item(index) } {
                Ok(device) => EndpointReading {
                    index,
                    id: device_id(&device),
                    properties: properties(&device),
                },
                Err(error) => EndpointReading {
                    index,
                    id: Err(failure("IMMDeviceCollection::Item", &error)),
                    properties: Ok(EndpointProperties::default()),
                },
            }
        })
        .collect();
    Ok(readings)
}

/// The endpoint ID of `device`, or why it couldn't be read.
pub(super) fn device_id(device: &IMMDevice) -> Result<String, String> {
    // SAFETY: GetId hands over a COM-allocated string, which
    // take_com_string copies and frees.
    let text = unsafe { device.GetId() }.map_err(|error| failure("IMMDevice::GetId", &error))?;
    // SAFETY: as above.
    unsafe { take_com_string(text) }.ok_or_else(|| "IMMDevice::GetId gave no ID".to_owned())
}

/// The properties of `device` the listing uses, or why its property store
/// couldn't be opened. A property that can't be read is left out.
pub(super) fn properties(device: &IMMDevice) -> Result<EndpointProperties, String> {
    // SAFETY: opens the endpoint's own property store for reading.
    let store = unsafe { device.OpenPropertyStore(STGM_READ) }
        .map_err(|error| failure("IMMDevice::OpenPropertyStore", &error))?;
    Ok(EndpointProperties {
        name: string_property(&store, &PKEY_Device_FriendlyName),
        form_factor: u32_property(&store, &PKEY_AudioEndpoint_FormFactor),
        enumerator: string_property(&store, &PKEY_Device_EnumeratorName),
        display_port: string_property(&store, &PKEY_AudioEndpoint_JackSubType)
            .and_then(|text| GUID::try_from(text.trim_matches(['{', '}'])).ok())
            == Some(KSNODETYPE_DISPLAYPORT_INTERFACE),
        channels: format_channels(&store, &PKEY_AudioEngine_DeviceFormat),
        vb_cable: device_id(device).is_ok_and(|id| {
            super::vb_cable::endpoint_is_vb_cable(
                &id,
                string_property(&store, &PKEY_DeviceInterface_FriendlyName).as_deref(),
            )
        }),
    })
}

/// The channels of `device`'s driver default format; none when its store or
/// the property can't be read.
pub(super) fn oem_channels(device: &IMMDevice) -> Option<u16> {
    // SAFETY: opens the endpoint's own property store for reading.
    let store = unsafe { device.OpenPropertyStore(STGM_READ) }.ok()?;
    format_channels(&store, &PKEY_AudioEngine_OEMFormat)
}

/// What else `device` reports that might tell VB-CABLE's two inputs apart,
/// for the switch's log line only: its speaker mask, form factor, jack
/// subtype, mix format channels and the widest data range of its KS pin.
pub(super) fn probe(device: &IMMDevice) -> String {
    let read = |value: Option<String>| value.unwrap_or_else(|| "unreadable".to_owned());
    // SAFETY: opens the endpoint's own property store for reading.
    let store = unsafe { device.OpenPropertyStore(STGM_READ) }.ok();
    let property = |key: &PROPERTYKEY| store.as_ref().and_then(|store| u32_property(store, key));
    format!(
        "physical speakers {}, form factor {}, jack subtype {}, mix channels {}, pin {}",
        read(property(&PKEY_AudioEndpoint_PhysicalSpeakers).map(|mask| format!("0x{mask:X}"))),
        read(property(&PKEY_AudioEndpoint_FormFactor).map(|form| form.to_string())),
        read(
            store
                .as_ref()
                .and_then(|store| string_property(store, &PKEY_AudioEndpoint_JackSubType))
        ),
        read(mix_channels(device).map(|channels| channels.to_string())),
        pin_channels(device).unwrap_or_else(|why| why),
    )
}

/// The channels of the shared-mode mix format of `device`.
fn mix_channels(device: &IMMDevice) -> Option<u16> {
    // SAFETY: activates an audio client on the live endpoint and reads the
    // mix format it hands over, which ComMemory frees.
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).ok()?;
        let format = ComMemory::new(client.GetMixFormat().ok()?);
        (!format.as_ptr().is_null()).then(|| (*format.as_ptr()).nChannels)
    }
}

/// The KS pin behind `device` and the most channels its audio data ranges
/// allow, as "<pin> max <channels>", or which call failed.
fn pin_channels(device: &IMMDevice) -> Result<String, String> {
    let short =
        |call: &str, error: windows::core::Error| format!("{call} 0x{:08X}", error.code().0);
    // SAFETY: COM calls on live objects; the connected device ID is copied
    // and freed by take_com_string; the data range buffer is owned here and
    // read only within the byte count the driver returned.
    unsafe {
        let topology: IDeviceTopology = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|error| short("IDeviceTopology", error))?;
        let connector = topology
            .GetConnector(0)
            .map_err(|error| short("GetConnector", error))?;
        let connected = connector
            .GetConnectedTo()
            .map_err(|error| short("GetConnectedTo", error))?;
        let pin = connected
            .cast::<IPart>()
            .and_then(|part| part.GetLocalId())
            .map_err(|error| short("GetLocalId", error))?
            & 0xFFFF;
        let filter_id = take_com_string(
            connector
                .GetDeviceIdConnectedTo()
                .map_err(|error| short("GetDeviceIdConnectedTo", error))?,
        )
        .ok_or_else(|| "GetDeviceIdConnectedTo empty".to_owned())?;
        let filter_wide: Vec<u16> = filter_id.encode_utf16().chain([0]).collect();
        let control: IKsControl = enumerator()
            .map_err(|error| error.to_string())?
            .GetDevice(PCWSTR(filter_wide.as_ptr()))
            .map_err(|error| short("GetDevice", error))?
            .Activate(CLSCTX_ALL, None)
            .map_err(|error| short("IKsControl", error))?;
        let mut request = KSP_PIN {
            PinId: pin,
            ..Default::default()
        };
        request.Property.Anonymous.Anonymous = KSIDENTIFIER_0_0 {
            Set: KSPROPSETID_Pin,
            Id: KSPROPERTY_PIN_DATARANGES.0 as u32,
            Flags: KSPROPERTY_TYPE_GET,
        };
        let mut buffer = vec![0u8; 4096];
        let mut returned = 0u32;
        control
            .KsProperty(
                (&raw const request).cast::<KSIDENTIFIER>(),
                size_of::<KSP_PIN>() as u32,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut returned,
            )
            .map_err(|error| short("KSPROPERTY_PIN_DATARANGES", error))?;
        let ranges = &buffer[..(returned as usize).min(buffer.len())];
        Ok(format!(
            "{pin} max {}",
            max_range_channels(ranges).map_or("unreadable".to_owned(), |max| max.to_string())
        ))
    }
}

/// The largest `MaximumChannels` among the audio ranges of a
/// `KSMULTIPLE_ITEM` list of `KSDATARANGE`s.
fn max_range_channels(list: &[u8]) -> Option<u32> {
    let word = |at: usize| {
        list.get(at..at + 4)
            .map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };
    let count = word(4)?;
    let mut at = 8;
    let mut max = None;
    for _ in 0..count {
        let size = word(at)? as usize;
        if size == 0 {
            break;
        }
        let major = KSDATAFORMAT_TYPE_AUDIO;
        let mut expected = major.data1.to_le_bytes().to_vec();
        expected.extend(major.data2.to_le_bytes());
        expected.extend(major.data3.to_le_bytes());
        expected.extend(major.data4);
        let audio = list.get(at + 16..at + 32) == Some(&expected[..]);
        if audio && size >= size_of::<KSDATARANGE_AUDIO>() {
            max = max.max(word(at + 64));
        }
        at += (size + 7) & !7;
    }
    max
}

/// System.Devices.AudioDevice.RawProcessingSupported, as Microsoft documents
/// it; declared here so the large module that defines it stays out.
const RAW_PROCESSING_SUPPORTED: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x8943b373_388c_4395_b557_bc6dbaffafdb),
    pid: 2,
};

/// Whether `device` offers its signal without its effects (raw mode); no
/// when its store or the property can't be read.
pub(super) fn raw_processing_supported(device: &IMMDevice) -> bool {
    // SAFETY: opens the endpoint's own property store for reading, and reads
    // one property into a PROPVARIANT this function owns and clears; its
    // flag is read only when the variant says it holds one.
    unsafe {
        let Ok(store) = device.OpenPropertyStore(STGM_READ) else {
            return false;
        };
        let Ok(mut value) = store.GetValue(&RAW_PROCESSING_SUPPORTED) else {
            return false;
        };
        let supported = value.Anonymous.Anonymous.vt == VT_BOOL
            && value.Anonymous.Anonymous.Anonymous.boolVal.0 != 0;
        let _ = PropVariantClear(&mut value);
        supported
    }
}

/// The channels of a `WAVEFORMATEX` held as raw bytes: its `nChannels`,
/// after the two-byte format tag. None when the bytes are shorter than a
/// `WAVEFORMATEX` (18) or name no channel.
fn blob_channels(blob: &[u8]) -> Option<u16> {
    if blob.len() < 18 {
        return None;
    }
    let channels = u16::from_le_bytes([blob[2], blob[3]]);
    (channels > 0).then_some(channels)
}

/// The channels of the wave format `store` holds as a blob under `key`.
fn format_channels(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<u16> {
    // SAFETY: reads one property into a PROPVARIANT this function owns and
    // clears; its blob is read only when the variant says it holds one, and
    // only within the size it gives, before the clear frees it.
    unsafe {
        let mut value = store.GetValue(key).ok()?;
        let channels = if value.Anonymous.Anonymous.vt == VT_BLOB {
            let blob = value.Anonymous.Anonymous.Anonymous.blob;
            (!blob.pBlobData.is_null())
                .then(|| {
                    blob_channels(std::slice::from_raw_parts(
                        blob.pBlobData,
                        blob.cbSize as usize,
                    ))
                })
                .flatten()
        } else {
            None
        };
        let _ = PropVariantClear(&mut value);
        channels
    }
}

/// A failed call, for a listing note.
fn failure(call: &str, error: &windows::core::Error) -> String {
    // `{:08X}` of a negative i32 prints its two's complement, the way
    // Windows writes HRESULTs.
    format!("{call} failed (0x{:08X})", error.code().0)
}

/// A string property of `store`, if it holds one under `key`.
pub(super) fn string_property(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    // SAFETY: reads one property into a PROPVARIANT this function owns and
    // clears; its string is read only when the variant says it holds one.
    unsafe {
        let mut value = store.GetValue(key).ok()?;
        let text = if value.Anonymous.Anonymous.vt == VT_LPWSTR {
            value.Anonymous.Anonymous.Anonymous.pwszVal.to_string().ok()
        } else {
            None
        };
        let _ = PropVariantClear(&mut value);
        text
    }
}

/// An unsigned 32-bit property of `store`, if it holds one under `key`.
fn u32_property(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<u32> {
    // SAFETY: reads one property into a PROPVARIANT this function owns and
    // clears; its number is read only when the variant says it holds one.
    unsafe {
        let mut value = store.GetValue(key).ok()?;
        let number = (value.Anonymous.Anonymous.vt == VT_UI4)
            .then(|| value.Anonymous.Anonymous.Anonymous.ulVal);
        let _ = PropVariantClear(&mut value);
        number
    }
}

/// Watches for render and capture endpoints being added, removed, enabled,
/// disabled or renamed, for a new default render endpoint, and for a
/// device whose format changed (S330). A thread of its own holds the
/// registration, so the watcher can be used from any thread. Dropping it
/// waits for that thread as a [`Worker`] does: unregistering can hang while
/// Windows audio doesn't answer.
pub(super) struct DeviceWatcher {
    notes: Arc<DeviceNotes>,
    stop: Arc<Event>,
    thread: Worker,
}

/// What the listener noted since the watcher's owner last looked.
#[derive(Default)]
pub(super) struct DeviceNotes {
    /// Endpoints changed.
    changed: AtomicBool,
    /// The endpoints whose device format Windows said changed.
    formats: Mutex<BTreeSet<String>>,
}

impl DeviceNotes {
    fn note_format(&self, id: String) {
        self.formats
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id);
    }
}

impl DeviceWatcher {
    pub(super) fn start() -> Result<DeviceWatcher, BackendError> {
        DeviceWatcher::start_with(READY_TIMEOUT, &WINDOWS_AUDIO, watch)
    }

    /// A watcher whose thread runs `body`, which notes what changed in the
    /// notes it's given and ends once the event it's given is set. See
    /// [`spawn_worker_within`] for `timeout` and `stuck`.
    fn start_with(
        timeout: Duration,
        stuck: &'static StuckThreads,
        body: impl FnOnce(&Arc<DeviceNotes>, &Event, Ready) + Send + 'static,
    ) -> Result<DeviceWatcher, BackendError> {
        let notes = Arc::new(DeviceNotes::default());
        let stop = Arc::new(Event::manual_reset()?);
        let (thread, ()) = {
            let notes = Arc::clone(&notes);
            let stop = Arc::clone(&stop);
            spawn_worker_within("audiosync-devices", timeout, stuck, move |ready| {
                body(&notes, &stop, ready);
            })?
        };
        Ok(DeviceWatcher {
            notes,
            stop,
            thread,
        })
    }

    /// Whether endpoints changed since the last call.
    pub(super) fn take_changed(&self) -> bool {
        self.notes.changed.swap(false, Ordering::AcqRel)
    }

    /// The endpoints whose device format Windows said changed since the
    /// last call.
    pub(super) fn take_format_changes(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .notes
                .formats
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
        .into_iter()
        .collect()
    }
}

impl Drop for DeviceWatcher {
    fn drop(&mut self) {
        // The thread unregisters its listener and ends.
        self.stop.set();
        self.thread.finish();
    }
}

/// The watcher thread: registers, waits for the stop request, unregisters.
fn watch(notes: &Arc<DeviceNotes>, stop: &Event, ready: Ready) {
    let _apartment = match Apartment::enter() {
        Ok(apartment) => apartment,
        Err(error) => return ready.fail(error),
    };
    let registration = match Registration::new(notes) {
        Ok(registration) => registration,
        Err(error) => return ready.fail(error),
    };
    if !ready.ok(()) {
        // Nobody waits for this watcher anymore, and nothing would stop it.
        return;
    }
    // SAFETY: waits on an event that outlives this thread's use of it.
    unsafe { WaitForSingleObject(stop.raw(), INFINITE) };
    drop(registration);
}

/// A registered listener, unregistered on drop.
struct Registration {
    enumerator: IMMDeviceEnumerator,
    listener: IMMNotificationClient,
}

impl Registration {
    fn new(notes: &Arc<DeviceNotes>) -> Result<Registration, BackendError> {
        let enumerator = enumerator()?;
        let listener: IMMNotificationClient = DeviceListener {
            notes: Arc::clone(notes),
        }
        .into();
        // SAFETY: the listener stays alive and registered until this value
        // unregisters it on drop.
        unsafe { enumerator.RegisterEndpointNotificationCallback(&listener) }.map_err(|error| {
            system_error(
                "IMMDeviceEnumerator::RegisterEndpointNotificationCallback",
                &error,
            )
        })?;
        Ok(Registration {
            enumerator,
            listener,
        })
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: unregisters the listener registered on this enumerator.
        let _ = unsafe {
            self.enumerator
                .UnregisterEndpointNotificationCallback(&self.listener)
        };
    }
}

/// Raises a flag when endpoints change, and notes the ID of a device whose
/// format changed. Windows calls it on its own threads and asks it not to
/// wait or call back into the enumerator, so it only stores what it was
/// told. `#[implement]` objects are agile (they answer `IAgileObject` and use
/// the free-threaded marshaler), so the calls reach it directly.
#[implement(IMMNotificationClient)]
struct DeviceListener {
    notes: Arc<DeviceNotes>,
}

impl DeviceListener {
    fn note(&self) {
        self.notes.changed.store(true, Ordering::Release);
    }
}

impl IMMNotificationClient_Impl for DeviceListener_Impl {
    fn OnDeviceStateChanged(
        &self,
        _device_id: &PCWSTR,
        _new_state: DEVICE_STATE,
    ) -> windows_core::Result<()> {
        self.note();
        Ok(())
    }

    fn OnDeviceAdded(&self, _device_id: &PCWSTR) -> windows_core::Result<()> {
        self.note();
        Ok(())
    }

    fn OnDeviceRemoved(&self, _device_id: &PCWSTR) -> windows_core::Result<()> {
        self.note();
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        _role: ERole,
        _default_device_id: &PCWSTR,
    ) -> windows_core::Result<()> {
        if flow == eRender {
            self.note();
        }
        Ok(())
    }

    fn OnPropertyValueChanged(
        &self,
        device_id: &PCWSTR,
        key: &PROPERTYKEY,
    ) -> windows_core::Result<()> {
        if *key == PKEY_Device_FriendlyName {
            self.note();
        } else if *key == PKEY_AudioEngine_DeviceFormat && !device_id.is_null() {
            // SAFETY: Windows passes a NUL-terminated ID that lives through
            // the call.
            if let Ok(id) = unsafe { device_id.to_string() } {
                self.notes.note_format(id);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;

    /// How long the fake Windows audio hangs before it answers again.
    const HANG: Duration = Duration::from_secs(3);

    /// How long a test waits for an answer.
    const TIMEOUT: Duration = Duration::from_millis(200);

    #[test]
    fn a_device_format_blob_gives_its_channel_count() {
        // WAVE_FORMAT_EXTENSIBLE, 8 channels, then the rest of a WAVEFORMATEX.
        let mut eight = vec![0xFE, 0xFF, 8, 0];
        eight.resize(40, 0);
        assert_eq!(blob_channels(&eight), Some(8));
        assert_eq!(blob_channels(&eight[..17]), None);
        let mut none = vec![1, 0, 0, 0];
        none.resize(18, 0);
        assert_eq!(blob_channels(&none), None);
        assert_eq!(blob_channels(&[]), None);
    }

    #[test]
    fn a_device_thread_that_hangs_unregistering_its_listener_doesnt_hold_quitting() {
        static STUCK: StuckThreads = StuckThreads::new();
        let (answer, hung) = mpsc::channel::<()>();
        let (unregistered, done) = mpsc::channel();
        let mut watcher =
            DeviceWatcher::start_with(READY_TIMEOUT, &STUCK, move |_changed, stop, ready| {
                if ready.ok(()) {
                    // SAFETY: waits on an event that outlives this thread's use
                    // of it.
                    unsafe { WaitForSingleObject(stop.raw(), INFINITE) };
                    // Unregistering the listener hangs until Windows audio
                    // answers.
                    let _ = hung.recv();
                    let _ = unregistered.send(());
                }
            })
            .expect("it starts");
        watcher.thread.set_timeout(TIMEOUT);
        let answers = thread::spawn(move || {
            thread::sleep(HANG);
            drop(answer);
        });
        let started = Instant::now();
        drop(watcher);
        let waited = started.elapsed();
        assert!(waited < HANG / 2, "the drop waited {waited:?}");
        assert!(STUCK.any(), "the thread counts as stuck");
        // Once Windows audio answers, the thread still unregisters, and
        // ends.
        assert_eq!(done.recv_timeout(HANG * 3), Ok(()));
        assert!(STUCK.none_within(HANG), "the thread ends");
        answers.join().expect("the answer comes");
    }
}
