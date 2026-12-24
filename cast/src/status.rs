//! `RECEIVER_STATUS` as the sender reads it (C37).

use serde_json::{Map, Value};

use crate::error::LaunchError;
use crate::media::device_text;
use crate::message::DEFAULT_MEDIA_RECEIVER;

/// The Backdrop app, a device's idle screen (C81).
const BACKDROP: &str = "E8C28D3C";

/// Most apps of one status the log names.
const MAX_LOGGED_APPS: usize = 8;

/// `volume.controlType` (C37, C68).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlType {
    Attenuation,
    Fixed,
    Master,
    /// A value no source names, kept as sent.
    Other(String),
}

/// The device volume of a status (C37).
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceVolume {
    /// Meaningful only with `has_level`.
    pub level: f64,
    /// Whether a status gave the level; the first one may leave it out (C105).
    pub has_level: bool,
    pub muted: bool,
    pub control_type: ControlType,
    pub step_interval: Option<f64>,
}

impl Default for DeviceVolume {
    fn default() -> DeviceVolume {
        DeviceVolume {
            level: 1.0,
            has_level: false,
            muted: false,
            control_type: ControlType::Attenuation,
            step_interval: None,
        }
    }
}

/// How far a reported level may be from a level the host sent and still
/// answer it: devices report 32-bit floats.
const ANSWER_TOLERANCE: f64 = 0.005;

fn unit(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// The zone level of a speaker in no zone (C104).
pub const NO_ZONE_LEVEL: f64 = 1.0;

/// The level the host sends for the speaker's zone ([`NO_ZONE_LEVEL`]
/// outside a zone), 0.0 to 1.0, and its own level, which may pass 1.0:
/// zone × own, at most 1.0 (C104). The master scales the audio instead
/// (ENGINE_SPEC S415). Anything not finite counts as 0.
pub fn device_level(zone: f64, own: f64) -> f64 {
    (unit(zone) * own_unit(own)).min(1.0)
}

/// An own level: at least 0 and unbounded above; 0 when not finite.
fn own_unit(value: f64) -> f64 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

/// The own level a row moved to `row`, 0 to 100, stores: row ÷ zone,
/// unclamped, so the device gets the row itself. None at zone 0, where the
/// move sends nothing, or when `row` isn't finite.
pub fn row_own_level(row: f64, zone: f64) -> Option<f64> {
    let zone = unit(zone);
    (row.is_finite() && zone > 0.0).then(|| row.clamp(0.0, 100.0) / 100.0 / zone)
}

/// The own level a reported level means at `zone` (C104): level ÷ zone,
/// unclamped above; `own` as it is at zone 0 or when a value isn't finite.
pub fn own_level(reported: f64, zone: f64, own: f64) -> f64 {
    if !reported.is_finite() || !zone.is_finite() || zone <= 0.0 {
        return own;
    }
    unit(reported) / zone.min(1.0)
}

/// The own level a session starts from (C105): the one kept, whatever the
/// first status reports; without one, that status's level read as
/// [`own_level`] reads it.
pub fn start_own_level(zone: f64, own: Option<f64>, reported: f64) -> f64 {
    match own.filter(|own| own.is_finite()) {
        Some(own) => own.max(0.0),
        None => own_level(reported, zone, unit(reported)),
    }
}

/// Whether a reported level is the device's answer to `sent` (C104).
pub fn answers_level(sent: f64, reported: f64) -> bool {
    (sent - reported).abs() <= ANSWER_TOLERANCE
}

/// Whether a `stepInterval` is one: any other than above 0 and at most 1
/// counts as missing (C69).
fn usable_step(step: &f64) -> bool {
    *step > 0.0 && *step <= 1.0
}

/// [`answers_level`], or within half the `stepInterval` of a device that
/// rounds to its step (C70).
pub fn answers_volume(sent: f64, volume: &DeviceVolume) -> bool {
    volume.has_level
        && (answers_level(sent, volume.level)
            || volume
                .step_interval
                .filter(usable_step)
                .is_some_and(|step| (sent - volume.level).abs() < step / 2.0))
}

/// The level a dead channel left waiting for its turn or its answer (C70).
#[derive(Clone, Debug, PartialEq)]
pub struct LostVolume {
    pub ask: u64,
    pub level: f64,
    /// The asks and levels sent before it, unanswered too, oldest first.
    pub earlier: Vec<(u64, f64)>,
    /// The level the device last reported before it.
    pub before: Option<f64>,
    /// A level set elsewhere came in since and is the one in force instead.
    pub overtaken: bool,
}

impl LostVolume {
    /// Whether what the device reports after the reconnect shows that the
    /// level never reached it (C70).
    pub fn never_arrived(&self, reported: &DeviceVolume) -> bool {
        if self.overtaken || answers_volume(self.level, reported) {
            return false;
        }
        let Some(before) = self.before else {
            return true;
        };
        let earlier = self.earlier.iter().map(|&(_, level)| level);
        earlier
            .chain([before])
            .any(|level| answers_volume(level, reported))
    }
}

/// One entry of `applications` (C37).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Application {
    pub app_id: String,
    pub app_type: Option<String>,
    pub display_name: Option<String>,
    pub session_id: Option<String>,
    pub transport_id: Option<String>,
    pub namespaces: Vec<String>,
    pub status_text: Option<String>,
    pub is_idle_screen: bool,
}

impl Application {
    /// The app's `sessionId` and `transportId`, when it has both.
    pub fn session(&self) -> Option<AppSession> {
        Some(AppSession {
            session_id: self.session_id.clone()?,
            transport_id: self.transport_id.clone()?,
        })
    }

    /// Whether it is the device's idle screen (C81).
    fn is_idle(&self) -> bool {
        self.is_idle_screen || self.app_id == BACKDROP
    }
}

/// A running app the sender talks to (C42).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppSession {
    pub session_id: String,
    pub transport_id: String,
}

/// The `status` object of a `RECEIVER_STATUS` (C37).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReceiverStatus {
    pub volume: DeviceVolume,
    pub applications: Vec<Application>,
    /// The other fields as JSON, the two screen flags (C150) among them.
    pub other: Vec<(String, String)>,
}

impl ReceiverStatus {
    /// Reads the `status` field of a `RECEIVER_STATUS` payload. A missing or
    /// malformed part reads as its default.
    pub fn from_payload(payload: &Map<String, Value>) -> ReceiverStatus {
        let Some(status) = payload.get("status").and_then(Value::as_object) else {
            return ReceiverStatus::default();
        };
        let mut volume = DeviceVolume::default();
        if let Some(object) = status.get("volume").and_then(Value::as_object) {
            if let Some(level) = object.get("level").and_then(Value::as_f64) {
                volume.level = level;
                volume.has_level = true;
            }
            if let Some(muted) = object.get("muted").and_then(Value::as_bool) {
                volume.muted = muted;
            }
            if let Some(kind) = object.get("controlType").and_then(Value::as_str) {
                volume.control_type = match kind {
                    "attenuation" => ControlType::Attenuation,
                    "fixed" => ControlType::Fixed,
                    "master" => ControlType::Master,
                    other => ControlType::Other(device_text(other)),
                };
            }
            volume.step_interval = object
                .get("stepInterval")
                .and_then(Value::as_f64)
                .filter(usable_step);
        }
        let applications = status
            .get("applications")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(application).collect())
            .unwrap_or_default();
        let other = status
            .iter()
            .filter(|(key, _)| key.as_str() != "volume" && key.as_str() != "applications")
            .map(|(key, value)| (key.clone(), value.to_string()))
            .collect();
        ReceiverStatus {
            volume,
            applications,
            other,
        }
    }

    /// The running Default Media Receiver, if the status lists one (C40).
    pub fn default_media_receiver(&self) -> Option<&Application> {
        self.applications
            .iter()
            .find(|app| app.app_id == DEFAULT_MEDIA_RECEIVER)
    }

    /// Whether an app with this `sessionId` still runs (C43).
    pub fn has_session(&self, session_id: &str) -> bool {
        self.applications
            .iter()
            .any(|app| app.session_id.as_deref() == Some(session_id))
    }

    /// Whether the device runs nothing but its idle screen (C81).
    pub fn is_idle(&self) -> bool {
        self.applications.iter().all(Application::is_idle)
    }

    pub fn in_standby(&self) -> bool {
        self.flag("isStandBy") == "true"
    }

    /// Whether the screen shows the Cast input: `None` when the device doesn't
    /// say, or is in standby (C43).
    pub fn on_screen(&self) -> Option<bool> {
        match self.flag("isActiveInput") {
            "true" => Some(true),
            "false" if !self.in_standby() => Some(false),
            _ => None,
        }
    }

    /// Why a start nobody asked for leaves the device alone (C150). `plays` is
    /// whether a running Default Media Receiver plays anything, unknown until
    /// it was asked; one that doesn't counts as no app.
    pub fn left_alone(&self, plays: Option<bool>) -> Option<LaunchError> {
        let media_receiver = self
            .default_media_receiver()
            .and_then(Application::session)
            .is_some();
        let other_app = self
            .applications
            .iter()
            .any(|app| !app.is_idle() && !(media_receiver && app.app_id == DEFAULT_MEDIA_RECEIVER));
        if other_app || plays == Some(true) {
            Some(LaunchError::InUse(self.screen()))
        } else if media_receiver && plays.is_none() {
            None
        } else if self.in_standby() {
            Some(LaunchError::Standby(self.screen()))
        } else if self.flag("isActiveInput") == "false" {
            Some(LaunchError::InUse(self.screen()))
        } else {
            None
        }
    }

    /// What the device is used for now that somebody took it from the app
    /// session `ours`; `None` while it names nothing else (C43).
    pub fn taken_by(&self, ours: Option<&str>) -> Option<LaunchError> {
        let theirs = self
            .default_media_receiver()
            .is_some_and(|app| app.session_id.as_deref() != ours);
        self.left_alone(Some(theirs))
            .filter(|found| matches!(found, LaunchError::InUse(_)))
    }

    /// The two screen flags and the ID and type of each app, for the log: no
    /// names (C37).
    pub fn screen(&self) -> String {
        let apps: Vec<String> = self
            .applications
            .iter()
            .take(MAX_LOGGED_APPS)
            .map(|app| match &app.app_type {
                Some(kind) => format!("app {} ({kind})", device_text(&app.app_id)),
                None => format!("app {}", device_text(&app.app_id)),
            })
            .collect();
        format!(
            "active input {}, standby {}, {}",
            self.flag("isActiveInput"),
            self.flag("isStandBy"),
            if apps.is_empty() {
                "no app".to_owned()
            } else {
                apps.join(", ")
            }
        )
    }

    /// Only a boolean says something (C150).
    fn flag(&self, name: &str) -> &'static str {
        let value = self.other.iter().find(|(key, _)| key == name);
        match value.map(|(_, value)| value.as_str()) {
            None => "absent",
            Some("true") => "true",
            Some("false") => "false",
            Some("null") => "null",
            Some(_) => "not a flag",
        }
    }
}

fn application(value: &Value) -> Option<Application> {
    let object = value.as_object()?;
    let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(Application {
        app_id: text("appId")?,
        app_type: text("appType").as_deref().map(device_text),
        display_name: text("displayName").as_deref().map(device_text),
        session_id: text("sessionId"),
        transport_id: text("transportId"),
        namespaces: object
            .get("namespaces")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|entry| entry.get("name").and_then(Value::as_str))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        status_text: text("statusText").as_deref().map(device_text),
        is_idle_screen: object
            .get("isIdleScreen")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}
