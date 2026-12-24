//! A TV that sleeps until the sender's `LAUNCH` wakes it and then does only
//! what the test tells it, up to its first sound.

use std::time::Duration;

use audiosync_cast::message::{DEFAULT_MEDIA_RECEIVER, NS_RECEIVER, PLATFORM};
use serde_json::{Value, json};

use super::{Behavior, Command, FakeDevice, OnLaunch, OnLoad, app, json_message, media_status};

const TRANSPORT: &str = "transport-1";
const MEDIA_SESSION: i64 = 1;

pub struct WakingTv {
    pub device: FakeDevice,
    /// The `controlType` it reports once it is awake.
    pub control: &'static str,
    /// The level it last came to by itself, and the messages it had got by then.
    own: (f64, usize),
}

impl WakingTv {
    pub fn asleep_at(level: f64, control: &'static str) -> WakingTv {
        let device = FakeDevice::start(Behavior {
            on_launch: OnLaunch::Ignore,
            on_load: OnLoad::Ignore,
            volume: volume(level, control),
            ..Behavior::default()
        });
        WakingTv {
            device,
            control,
            own: (level, 0),
        }
    }

    /// Waits for the sender's `kind` and returns its request id.
    pub fn asked(&self, kind: &str) -> u64 {
        assert!(
            self.device.wait_for(kind, Duration::from_secs(20)),
            "no {kind}: {:?}",
            self.device.types()
        );
        let received = self.device.received();
        let request = received
            .iter()
            .find(|(_, _, payload)| payload["type"] == kind);
        request
            .and_then(|(_, _, payload)| payload["requestId"].as_u64())
            .expect("a request id")
    }

    /// Answers the `LAUNCH`, awake at `level`.
    pub fn wakes_at(&mut self, level: f64) {
        let launch = self.asked("LAUNCH");
        self.device.send(Command::SetApps(vec![app(
            DEFAULT_MEDIA_RECEIVER,
            "session-1",
            TRANSPORT,
        )]));
        self.reports(launch, level);
    }

    /// Its sound comes up at `level`, on its own or from its remote.
    pub fn goes_to(&mut self, level: f64) {
        self.reports(0, level);
    }

    /// Answers the `LOAD`: the stream is `BUFFERING`.
    pub fn answers_load(&self) {
        let load = self.asked("LOAD");
        let buffering = media_status(TRANSPORT, load, MEDIA_SESSION, "BUFFERING", None);
        self.device.send(Command::Send(buffering));
    }

    /// Its first sound, and the level that one is heard at.
    pub fn plays(&self) -> f64 {
        let heard_at = self.level();
        let playing = media_status(TRANSPORT, 0, MEDIA_SESSION, "PLAYING", None);
        self.device.send(Command::Send(playing));
        heard_at
    }

    /// The latest of the level it came to by itself and the ones it was sent since.
    fn level(&self) -> f64 {
        let (own, before) = self.own;
        self.device.received()[before..]
            .iter()
            .rev()
            .filter(|(_, _, payload)| payload["type"] == "SET_VOLUME")
            .find_map(|(_, _, payload)| payload["volume"]["level"].as_f64())
            .unwrap_or(own)
    }

    fn reports(&mut self, request: u64, level: f64) {
        self.own = (level, self.device.received().len());
        if self.control == "fixed" {
            self.device.send(Command::FixVolume);
        }
        self.device.send(Command::SetVolume(level, false));
        self.device.send(Command::Send(json_message(
            PLATFORM,
            "*",
            NS_RECEIVER,
            json!({"type": "RECEIVER_STATUS", "requestId": request, "status": {
                "volume": volume(level, self.control),
                "applications": [app(DEFAULT_MEDIA_RECEIVER, "session-1", TRANSPORT)],
            }}),
        )));
    }
}

fn volume(level: f64, control: &str) -> Value {
    json!({"level": level, "muted": false, "controlType": control, "stepInterval": 0.05})
}
