//! A fake Cast device for the tests: a TLS server on 127.0.0.1 with a
//! self-signed certificate made for each test, speaking the framing of
//! section 3, answering the connection, heartbeat, receiver and media
//! namespaces as the spec describes, and fetching the stream URL of a
//! `LOAD` over HTTP, with switches for the error cases. It accepts one
//! connection after another and keeps its apps and media across them.

#![allow(dead_code)]

mod crash_dump;
pub mod http;
pub mod waking_tv;

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use audiosync_cast::discovery::{DeviceKey, DeviceList};
use audiosync_cast::error::LaunchError;
use audiosync_cast::framing::{FrameReader, encode_frame};
use audiosync_cast::group::GroupRecords;
use audiosync_cast::message::{
    CastMessage, DEFAULT_MEDIA_RECEIVER, NS_CONNECTION, NS_DEVICE_AUTH, NS_HEARTBEAT, NS_MEDIA,
    NS_MULTIZONE, NS_RECEIVER, PLATFORM, PayloadType, ProtocolVersion, SENDER,
};
use audiosync_cast::session::{SessionEnd, SessionError, SessionEvent};
use rsa::pkcs8::EncodePrivateKey;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{CipherSuite, ServerConfig, ServerConnection, StreamOwned, SupportedCipherSuite};
use serde_json::{Value, json};

/// Moves a session's records to a device at `address`, as the host's list
/// does.
pub fn move_records(records: &GroupRecords, address: SocketAddr) {
    let mut list = DeviceList::new();
    list.add_manual(address);
    list.follow(DeviceKey::Manual(address), records);
}

/// How the fake device answers `LAUNCH`.
#[derive(Clone, Debug, PartialEq)]
pub enum OnLaunch {
    Start,
    /// A start this long after the `LAUNCH`.
    StartAfter(Duration),
    Refuse(&'static str),
    /// `LAUNCH_ERROR` with `CANCELLED` once, then a start.
    CancelOnce,
    /// `LAUNCH_ERROR` with `CANCELLED` every time.
    CancelAlways,
    /// No answer to the first `LAUNCH`, then a start.
    IgnoreOnce,
    /// `LAUNCH_ERROR` with this reason once, then a start.
    RefuseOnce(&'static str),
    Ignore,
}

/// How the fake device answers `LOAD`.
#[derive(Clone, Debug, PartialEq)]
pub enum OnLoad {
    /// `BUFFERING` as the reply, then the fetch, then `PLAYING`.
    Play,
    /// The reply, and no fetch at all.
    NoFetch,
    /// The reply and the fetch, but never `PLAYING`.
    NeverPlay,
    /// As [`OnLoad::NeverPlay`], its reply this much later.
    ReplyLate(Duration),
    /// The reply, then `IDLE` with this reason before any `PLAYING`.
    IdleBeforePlaying(&'static str),
    /// The reply, `IDLE` without an `idleReason`, then the fetch and
    /// `PLAYING`, as a player that has not started the item yet.
    IdleThenPlay,
    /// An error reply of this type with these extra fields.
    Error(&'static str, Value),
    Ignore,
    /// No reply; the connection drops, as on a device whose network went
    /// away during the `LOAD`.
    Drop,
    /// The device starts a new media session for the `LOAD`, then the
    /// connection drops before any reply.
    DropAfterStart,
    /// No reply; another sender takes the device over, as
    /// [`Command::TakeOver`].
    TakeOver,
    /// Another sender's `LOAD` in the same app ends this one, by an error
    /// reply of type `.0` or, for `INTERRUPTED`, by the reply and `IDLE` with
    /// that reason; the app then lists the content `.1`, or no media yet.
    LoadedOver(&'static str, Option<&'static str>),
}

/// How the fake device answers a media `GET_STATUS`.
#[derive(Clone, Debug, PartialEq)]
pub enum OnMediaStatus {
    /// One `PLAYING` entry for the current media session.
    Playing,
    /// One `PAUSED` entry for the current media session.
    Paused,
    /// As `Playing`, but until a `LOAD` starts one `IDLE` entry that names
    /// neither content nor a reason.
    IdleUntilLoaded,
    /// A `MEDIA_STATUS` with an empty `status` list.
    Empty,
    /// The connection drops at the first question; later ones are answered
    /// as `Playing`.
    DropOnce,
    Ignore,
}

/// How the fake device answers the device authentication challenge.
#[derive(Clone, Copy, Debug)]
pub enum OnAuth {
    /// The payload `.0` makes from the challenge's payload and the
    /// connection's certificate; that certificate then lasts two days (C124).
    Answer(fn(&[u8], &[u8]) -> Vec<u8>),
    /// An `AuthError` with `INTERNAL_ERROR`.
    Decline,
    Ignore,
    /// A binary payload that is no `DeviceAuthMessage`.
    Garbage,
    /// The connection drops instead of a reply.
    Close,
}

/// The key type of the fake device's certificate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerKey {
    /// ECDSA P-256: rustls then negotiates only ECDHE-ECDSA suites in TLS 1.2.
    Ecdsa,
    /// RSA 2048, for the ECDHE-RSA suites devices negotiate (C20).
    Rsa,
}

/// The fake device's switches.
#[derive(Clone, Debug)]
pub struct Behavior {
    pub answer_status: bool,
    pub answer_ping: bool,
    pub on_launch: OnLaunch,
    pub on_load: OnLoad,
    /// A `LOAD` of this `contentType` is answered this way instead.
    pub on_load_of: Option<(&'static str, OnLoad)>,
    /// The first `LOAD`s are answered in this order, later ones as above.
    pub load_script: Vec<OnLoad>,
    pub on_media_status: OnMediaStatus,
    pub answer_media_stop: bool,
    pub answer_stop: bool,
    /// Apps already running when the sender connects.
    pub apps: Vec<Value>,
    pub volume: Value,
    /// Only TLS 1.2 on the server side.
    pub tls12_only: bool,
    pub key: ServerKey,
    /// The one cipher suite the server accepts; `None` accepts all of
    /// rustls's.
    pub suite: Option<SupportedCipherSuite>,
    /// The certificate's subject names; never the address the client uses.
    pub names: Vec<String>,
    /// A group's `status.devices`, sent as `MULTIZONE_STATUS` to a
    /// multizone `GET_STATUS`; `None` leaves it unanswered.
    pub members: Option<Value>,
    /// The level the device keeps and reports for a `SET_VOLUME` level, for
    /// a device that rounds (CAST_SPEC G11) or a group that answers with a
    /// level of its own (G1 e); `None` keeps the level sent.
    pub volume_answer: Option<fn(f64) -> f64>,
    /// The device sends `PING` every `.0` and drops the connection, without
    /// a TLS close, once its oldest unanswered `PING` is `.1` old (C35, G12).
    pub device_ping: Option<(Duration, Duration)>,
    /// A new self-signed certificate for every connection, as a device
    /// that made one at a reboot (G4).
    pub new_certificate_each_connection: bool,
    /// The stream is read at this fraction of a 48 kHz stereo 16-bit WAV
    /// stream's byte rate, as a device whose output clock runs slow (C75);
    /// `None` reads as fast as the audio arrives.
    pub read_pace: Option<f64>,
    pub on_auth: OnAuth,
    /// The position of the first `LOAD` that plays stands still at `.0` s
    /// for `.1` and then moves on, timed by the device's own clock (C143).
    pub hold_position: Option<(f64, Duration)>,
    /// The position the `PLAYING` status after a `LOAD` gives.
    pub playing_position: f64,
    /// `isActiveInput` and `isStandBy` of every status, null too; `None`
    /// leaves the field out.
    pub active_input: Option<Value>,
    pub standby: Option<Value>,
    /// Leave `applications` out of a status while no app runs.
    pub no_apps_field: bool,
    /// Apps opened right after the first `GET_STATUS` was answered; the
    /// device says so unasked.
    pub opened_after_status: Vec<Value>,
    /// Apps opened as the first `LAUNCH` arrives, told to nobody.
    pub opened_at_launch: Vec<Value>,
    /// The `status` list a media `GET_STATUS` finds before the first `LOAD`,
    /// another sender's media.
    pub others_media: Option<Value>,
    /// Somebody watches the device, whether its status can say so or not;
    /// see [`FakeDevice::disturbed`].
    pub watched: bool,
}

impl Default for Behavior {
    fn default() -> Behavior {
        Behavior {
            answer_status: true,
            answer_ping: true,
            on_launch: OnLaunch::Start,
            on_load: OnLoad::Play,
            on_load_of: None,
            load_script: Vec::new(),
            on_media_status: OnMediaStatus::Playing,
            answer_media_stop: true,
            answer_stop: true,
            apps: Vec::new(),
            volume: json!({"level": 0.4, "muted": false, "controlType": "attenuation", "stepInterval": 0.05}),
            tls12_only: false,
            key: ServerKey::Ecdsa,
            suite: None,
            names: vec!["not-this-device.example".to_owned()],
            members: None,
            volume_answer: None,
            device_ping: None,
            new_certificate_each_connection: false,
            read_pace: None,
            on_auth: OnAuth::Decline,
            hold_position: None,
            playing_position: 0.0,
            active_input: Some(json!(true)),
            standby: None,
            no_apps_field: false,
            opened_after_status: Vec::new(),
            opened_at_launch: Vec::new(),
            others_media: None,
            watched: false,
        }
    }
}

/// An address every connect to fails. A freed ephemeral port would not do:
/// a test running alongside may bind it again, and the connect then reaches
/// that test's fake device (a Windows runner did, 2026-10-25).
pub fn refused_address() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 0))
}

/// An address every connect to fails on our own network, as while it is down.
pub fn unrouted_address() -> SocketAddr {
    if cfg!(target_os = "linux") {
        SocketAddr::from(([224, 0, 0, 1], 8009))
    } else {
        refused_address()
    }
}

pub fn app(app_id: &str, session_id: &str, transport_id: &str) -> Value {
    json!({
        "appId": app_id,
        "displayName": "Default Media Receiver",
        "sessionId": session_id,
        "transportId": transport_id,
        "namespaces": [{"name": "urn:x-cast:com.google.cast.media"}],
        "statusText": "Ready to cast",
    })
}

/// A TV's own app, opened with its remote.
pub fn tv_app(app_id: &str) -> Value {
    json!({
        "appId": app_id,
        "appType": "ANDROID_TV",
        "displayName": "Some TV App",
        "isIdleScreen": false,
        "sessionId": "tv-session",
        "transportId": "tv-session",
        "namespaces": [],
        "statusText": "A Film",
    })
}

/// Whether the session ended because somebody else has the device (C43).
pub fn ended_in_use(event: &SessionEvent) -> bool {
    matches!(
        event,
        SessionEvent::Ended(SessionEnd::Failed(SessionError::Launch(
            LaunchError::InUse(_)
        )))
    )
}

/// A `MEDIA_STATUS` from the app at `transport` with one entry.
pub fn media_status(
    transport: &str,
    request_id: u64,
    media_session_id: i64,
    state: &str,
    idle_reason: Option<&str>,
) -> CastMessage {
    let mut entry = json!({
        "mediaSessionId": media_session_id,
        "playerState": state,
        "currentTime": 1.5,
    });
    if let Some(reason) = idle_reason {
        entry["idleReason"] = json!(reason);
    }
    json_message(
        transport,
        "*",
        NS_MEDIA,
        json!({"type": "MEDIA_STATUS", "requestId": request_id, "status": [entry]}),
    )
}

/// What the test tells the fake device to do between messages.
pub enum Command {
    Send(CastMessage),
    SendRaw(Vec<u8>),
    /// Drop a running app, as another sender would, and broadcast the
    /// status.
    TakeOver,
    /// Broadcast the status as it is now.
    Broadcast,
    /// Close the current TCP connection without a TLS close, then accept
    /// the next one.
    DropConnection,
    /// [`Command::DropConnection`], and from then on accept on ::1 only,
    /// as a device whose host's IPv4 address went away.
    MoveToIpv6,
    /// Forget the running apps without telling anyone.
    ClearApps,
    /// Leave `level` out of the volume of every later status.
    ForgetLevel,
    /// Report a fixed volume control in every later status.
    FixVolume,
    /// Set the level and mute without telling anyone, as a device that
    /// restarts at a volume of its own.
    SetVolume(f64, bool),
    /// Drop the connection at the next `SET_VOLUME`, neither applied nor
    /// answered, forgetting the running apps too when true.
    DropOnVolume(bool),
    /// What a media `GET_STATUS` finds until the next `LOAD`: no media
    /// session for `None`, one playing this content for `Some`, as an app
    /// started on the device while the sender is cut off. Asked for another
    /// media session by its id, it finds none.
    AppMedia(Option<String>),
    /// The device gave up on its fetch of the stream: until the next `LOAD`
    /// a media `GET_STATUS` finds its media session `IDLE` with `ERROR`.
    FetchDied,
    /// Replace the running apps without telling anyone, as an app opened
    /// on the device while the sender is cut off.
    SetApps(Vec<Value>),
    /// Set [`Behavior::active_input`] and [`Behavior::standby`] without
    /// telling anyone, as a TV switched to another input or off meanwhile.
    SetFlags(Option<Value>, Option<Value>),
    /// Stop reading the current connection, so the sender's writes fill
    /// the socket buffers and then block.
    Stall,
    /// Do nothing for this long, as a device thread starved of the CPU.
    Pause(Duration),
    /// Leave the receiver's `GET_STATUS` unanswered on the current
    /// connection; PING and the media namespace still answer.
    SilenceStatus,
    /// The position in answers to a media `GET_STATUS` stands still while
    /// the stream is read on, as a device that stops playing (C143).
    HoldPosition,
    /// The position moves on from where [`Command::HoldPosition`] left it.
    ReleasePosition,
    /// The device plays, and so reads the stream, at this fraction of real
    /// time from now on, its position telling the truth; 1.0 plays on at
    /// real time from where it got to, reading no faster than it plays.
    PlayAt(f64),
    /// The next `.1` answers to a media `GET_STATUS` give a position `.0` s
    /// lower than the device's own, which itself plays on (C143).
    Behind(f64, usize),
    /// While set, answers to a media `GET_STATUS` say `BUFFERING`.
    Buffering(bool),
    Disconnect,
}

/// One HTTP fetch of the stream by the fake device.
#[derive(Clone, Debug, Default)]
pub struct Fetch {
    pub head: String,
    /// The raw body bytes, chunk framing included, up to a cap.
    pub body: Vec<u8>,
    /// Every body byte read, chunk framing included, past the cap too.
    pub received: usize,
    /// Bytes waiting in the device's own socket when the latest cut ended:
    /// audio a device cut off by Wi-Fi would never have received.
    pub held_after_cut: Option<usize>,
    pub ended: bool,
}

pub struct FakeDevice {
    pub address: SocketAddr,
    /// The same device on ::1.
    pub address_v6: SocketAddr,
    pub log: Arc<Mutex<Vec<CastMessage>>>,
    pub fetches: Arc<Mutex<Vec<Fetch>>>,
    /// When each `LOAD` that plays arrived, on the device's clock.
    loads: Arc<Mutex<Vec<Instant>>>,
    /// When each media `GET_STATUS` arrived, on the device's clock.
    media_polls: Arc<Mutex<Vec<Instant>>>,
    pub connections: Arc<Mutex<u32>>,
    /// Accepted connections whose serving ended.
    hangups: Arc<Mutex<u32>>,
    disturbed: Arc<AtomicU32>,
    pub certificate_der: Vec<u8>,
    /// The cipher suite each finished handshake negotiated, in order.
    suites: Arc<Mutex<Vec<CipherSuite>>>,
    /// The certificate each connection was served with, in order.
    pub certificates: Arc<Mutex<Vec<Vec<u8>>>>,
    commands: mpsc::Sender<Command>,
    stop_fetching: Arc<AtomicBool>,
    /// While set, the device reads nothing of the stream, as one whose
    /// Wi-Fi dropped.
    pub stream_cut: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// A TLS server configuration with a fresh self-signed certificate, and
/// that certificate.
pub fn server_config(behavior: &Behavior) -> (Arc<ServerConfig>, Vec<u8>) {
    // The RSA key is fixed, so only a distinct serial keeps each certificate new.
    static SERIAL: AtomicU64 = AtomicU64::new(1);
    let key_pair = match behavior.key {
        ServerKey::Ecdsa => rcgen::KeyPair::generate().expect("ECDSA key"),
        ServerKey::Rsa => rcgen::KeyPair::from_pkcs8_der_and_sign_algo(
            &PrivatePkcs8KeyDer::from(rsa_pkcs8().to_vec()),
            &rcgen::PKCS_RSA_SHA256,
        )
        .expect("RSA key"),
    };
    let mut params = rcgen::CertificateParams::new(behavior.names.clone()).expect("names");
    params.serial_number = Some(SERIAL.fetch_add(1, Ordering::Relaxed).into());
    if let OnAuth::Answer(_) = behavior.on_auth {
        let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock");
        let now = rcgen::date_time_ymd(1970, 1, 1) + since_epoch;
        params.not_before = now - Duration::from_secs(86_400);
        params.not_after = now + Duration::from_secs(86_400);
    }
    let certificate = params
        .self_signed(&key_pair)
        .expect("certificate")
        .der()
        .clone();
    let private = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pair.serialize_der()));
    let mut provider = rustls::crypto::ring::default_provider();
    if let Some(suite) = behavior.suite {
        provider.cipher_suites = vec![suite];
    }
    let provider: Arc<CryptoProvider> = Arc::new(provider);
    let versions: &[&rustls::SupportedProtocolVersion] = if behavior.tls12_only {
        &[&rustls::version::TLS12]
    } else {
        rustls::ALL_VERSIONS
    };
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(vec![certificate.clone()], private)
        .expect("server config");
    (Arc::new(config), certificate.to_vec())
}

impl FakeDevice {
    pub fn start(behavior: Behavior) -> FakeDevice {
        FakeDevice::start_on(behavior, SocketAddr::from(([127, 0, 0, 1], 0)))
    }

    /// The device on `address` instead of 127.0.0.1 and a free port, for
    /// the example program.
    pub fn start_on(behavior: Behavior, address: SocketAddr) -> FakeDevice {
        let (config, certificate) = server_config(&behavior);
        let listener = TcpListener::bind(address).expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let address = listener.local_addr().expect("address");
        let mut listener = Some(listener);
        // A container may have no ::1.
        let listener_v6 = TcpListener::bind("[::1]:0")
            .or_else(|_| TcpListener::bind("127.0.0.1:0"))
            .expect("bind ::1");
        listener_v6.set_nonblocking(true).expect("nonblocking");
        let address_v6 = listener_v6.local_addr().expect("address");
        let log = Arc::new(Mutex::new(Vec::new()));
        let fetches = Arc::new(Mutex::new(Vec::new()));
        let loads = Arc::new(Mutex::new(Vec::new()));
        let media_polls = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(Mutex::new(0));
        let hangups = Arc::new(Mutex::new(0));
        let disturbed = Arc::new(AtomicU32::new(0));
        let stop_fetching = Arc::new(AtomicBool::new(false));
        let stream_cut = Arc::new(AtomicBool::new(false));
        let suites = Arc::new(Mutex::new(Vec::new()));
        let (commands, receiver) = mpsc::channel();
        let mut device = Device {
            certificate: certificate.clone(),
            apps: behavior.apps.clone(),
            behavior,
            launches: 0,
            media_session: 0,
            content: None,
            app_media: None,
            fetch_died: false,
            commands: commands.clone(),
            fetches: Arc::clone(&fetches),
            loads: Arc::clone(&loads),
            media_polls: Arc::clone(&media_polls),
            behind: (0.0, 0),
            buffering: false,
            stop_fetching: Arc::clone(&stop_fetching),
            stream_cut: Arc::clone(&stream_cut),
            ipv4_closed: false,
            status_silent: false,
            drop_on_volume: None,
            loaded_at: None,
            held: Duration::ZERO,
            held_since: None,
            held_share: 1.0,
            scripted_hold: None,
            play_rate: Arc::new(AtomicU64::new(f64::NAN.to_bits())),
            disturbed: Arc::clone(&disturbed),
        };
        let thread_log = Arc::clone(&log);
        let thread_connections = Arc::clone(&connections);
        let thread_hangups = Arc::clone(&hangups);
        let thread_suites = Arc::clone(&suites);
        let certificates = Arc::new(Mutex::new(vec![certificate.clone()]));
        let thread_certificates = Arc::clone(&certificates);
        let thread = thread::spawn(move || {
            loop {
                match receiver.try_recv() {
                    Ok(Command::Disconnect) | Err(mpsc::TryRecvError::Disconnected) => return,
                    Ok(Command::SetApps(apps)) => device.apps = apps,
                    Ok(Command::ClearApps) => device.apps.clear(),
                    Ok(Command::SetFlags(active_input, standby)) => {
                        device.behavior.active_input = active_input;
                        device.behavior.standby = standby;
                    }
                    Ok(_) | Err(mpsc::TryRecvError::Empty) => {}
                }
                if device.ipv4_closed {
                    listener = None;
                }
                let accepted = match listener.as_ref().map(TcpListener::accept) {
                    Some(Ok(accepted)) => Ok(accepted),
                    _ => listener_v6.accept(),
                };
                match accepted {
                    Ok((tcp, _)) => {
                        *thread_connections.lock().expect("count") += 1;
                        let _ = tcp.set_nonblocking(false);
                        let config = if device.behavior.new_certificate_each_connection
                            && *thread_connections.lock().expect("count") > 1
                        {
                            let (config, certificate) = server_config(&device.behavior);
                            thread_certificates
                                .lock()
                                .expect("certificates")
                                .push(certificate);
                            config
                        } else {
                            Arc::clone(&config)
                        };
                        let shut_down = serve(
                            tcp,
                            &config,
                            &mut device,
                            &thread_log,
                            &thread_suites,
                            &receiver,
                        );
                        *thread_hangups.lock().expect("hangups") += 1;
                        if shut_down {
                            return;
                        }
                    }
                    Err(_) => thread::sleep(Duration::from_millis(10)),
                }
            }
        });
        FakeDevice {
            address,
            address_v6,
            log,
            fetches,
            loads,
            media_polls,
            connections,
            hangups,
            disturbed,
            certificate_der: certificate,
            certificates,
            suites,
            commands,
            stop_fetching,
            stream_cut,
            thread: Some(thread),
        }
    }

    /// A sender for commands from another thread.
    pub fn commands(&self) -> mpsc::Sender<Command> {
        self.commands.clone()
    }

    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// Every message the sender sent, as (destination, namespace, payload).
    pub fn received(&self) -> Vec<(String, String, Value)> {
        self.log
            .lock()
            .expect("log")
            .iter()
            .map(|message| {
                let payload = message
                    .payload_utf8
                    .as_deref()
                    .and_then(|text| serde_json::from_str(text).ok())
                    .unwrap_or(Value::Null);
                (
                    message.destination_id.clone(),
                    message.namespace.clone(),
                    payload,
                )
            })
            .collect()
    }

    /// The `type` of each JSON message received; the binary device
    /// authentication challenge has none and is left out.
    pub fn types(&self) -> Vec<String> {
        self.received()
            .into_iter()
            .filter(|(_, namespace, _)| namespace != NS_DEVICE_AUTH)
            .map(|(_, _, payload)| payload["type"].as_str().unwrap_or("").to_owned())
            .collect()
    }

    /// The payloads of the messages of `kind` on `namespace`.
    pub fn payloads(&self, namespace: &str, kind: &str) -> Vec<Value> {
        self.received()
            .into_iter()
            .filter(|(_, ns, payload)| ns == namespace && payload["type"] == kind)
            .map(|(_, _, payload)| payload)
            .collect()
    }

    /// Waits until the sender sent a message of `kind`, up to `limit`.
    pub fn wait_for(&self, kind: &str, limit: Duration) -> bool {
        self.wait_for_count(kind, 1, limit)
    }

    /// Waits until the device has read `count` messages of `kind`.
    pub fn wait_for_count(&self, kind: &str, count: usize, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        while Instant::now() < until {
            if self.types().iter().filter(|t| *t == kind).count() >= count {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// Waits until every accepted connection has ended, up to `limit`. The
    /// log then holds all the sender wrote before closing, however late the
    /// device's thread got to read it.
    pub fn wait_for_hangup(&self, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        while Instant::now() < until {
            let accepted = self.connection_count();
            if accepted > 0 && *self.hangups.lock().expect("hangups") >= accepted {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        false
    }

    pub fn load_times(&self) -> Vec<Instant> {
        self.loads.lock().expect("loads").clone()
    }

    pub fn media_poll_times(&self) -> Vec<Instant> {
        self.media_polls.lock().expect("media polls").clone()
    }

    pub fn fetches(&self) -> Vec<Fetch> {
        self.fetches.lock().expect("fetches").clone()
    }

    /// Body bytes read over every fetch, without copying the bodies.
    pub fn bytes_read(&self) -> usize {
        let fetches = self.fetches.lock().expect("fetches");
        fetches.iter().map(|fetch| fetch.received).sum()
    }

    /// How many messages that change what a TV shows (`LAUNCH`, `LOAD`,
    /// `STOP`) came while somebody watched it.
    pub fn disturbed(&self) -> u32 {
        self.disturbed.load(Ordering::SeqCst)
    }

    pub fn negotiated_suites(&self) -> Vec<CipherSuite> {
        self.suites.lock().expect("suites").clone()
    }

    pub fn connection_count(&self) -> u32 {
        *self.connections.lock().expect("count")
    }

    pub fn join(mut self) {
        self.stop_fetching.store(true, Ordering::SeqCst);
        let _ = self.commands.send(Command::Disconnect);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub fn json_message(
    source: &str,
    destination: &str,
    namespace: &str,
    payload: Value,
) -> CastMessage {
    CastMessage {
        protocol_version: ProtocolVersion::Castv210 as i32,
        source_id: source.to_owned(),
        destination_id: destination.to_owned(),
        namespace: namespace.to_owned(),
        payload_type: PayloadType::String as i32,
        payload_utf8: Some(payload.to_string()),
        payload_binary: None,
    }
}

struct Device {
    /// The certificate it serves, unless a new one is made per connection.
    certificate: Vec<u8>,
    behavior: Behavior,
    apps: Vec<Value>,
    launches: u32,
    media_session: i64,
    /// The `contentId` of the latest `LOAD` that reached a media session.
    content: Option<Value>,
    /// Set by [`Command::AppMedia`].
    app_media: Option<Option<String>>,
    fetch_died: bool,
    commands: mpsc::Sender<Command>,
    fetches: Arc<Mutex<Vec<Fetch>>>,
    loads: Arc<Mutex<Vec<Instant>>>,
    media_polls: Arc<Mutex<Vec<Instant>>>,
    /// What is left of [`Command::Behind`].
    behind: (f64, usize),
    buffering: bool,
    stop_fetching: Arc<AtomicBool>,
    stream_cut: Arc<AtomicBool>,
    ipv4_closed: bool,
    status_silent: bool,
    /// Set by [`Command::DropOnVolume`].
    drop_on_volume: Option<bool>,
    /// When the latest `LOAD` that plays arrived.
    loaded_at: Option<Instant>,
    held: Duration,
    held_since: Option<Instant>,
    /// The part of the time since `held_since` that the device did not play.
    held_share: f64,
    scripted_hold: Option<(f64, Duration)>,
    /// The rate of [`Command::PlayAt`] as f64 bits; NaN before any.
    play_rate: Arc<AtomicU64>,
    disturbed: Arc<AtomicU32>,
}

impl Device {
    fn status(&self, request_id: u64) -> CastMessage {
        let mut status = json!({"volume": self.behavior.volume});
        if !(self.apps.is_empty() && self.behavior.no_apps_field) {
            status["applications"] = json!(self.apps);
        }
        if let Some(active) = &self.behavior.active_input {
            status["isActiveInput"] = active.clone();
        }
        if let Some(standby) = &self.behavior.standby {
            status["isStandBy"] = standby.clone();
        }
        json_message(
            PLATFORM,
            "*",
            NS_RECEIVER,
            json!({
                "type": "RECEIVER_STATUS",
                "requestId": request_id,
                "status": status,
            }),
        )
    }

    /// The position a media `GET_STATUS` answers: time played since the
    /// latest `LOAD`, 1 s of which went to the device's own buffer, less any
    /// time held; 1.5 before a `LOAD` plays.
    fn position(&self) -> f64 {
        let Some(loaded_at) = self.loaded_at else {
            return 1.5;
        };
        let held = self.held
            + self.held_since.map_or(Duration::ZERO, |since| {
                since.elapsed().mul_f64(self.held_share)
            });
        let position = loaded_at
            .elapsed()
            .saturating_sub(held)
            .saturating_sub(Duration::from_secs(1))
            .as_secs_f64();
        match self.scripted_hold {
            Some((at, hold)) if position > at => (position - hold.as_secs_f64()).max(at),
            _ => position,
        }
    }

    fn answer(&mut self, message: &CastMessage) -> Vec<CastMessage> {
        let payload: Value = message
            .payload_utf8
            .as_deref()
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or(Value::Null);
        let kind = payload["type"].as_str().unwrap_or("");
        let id = payload["requestId"].as_u64().unwrap_or(0);
        if self.behavior.watched && matches!(kind, "LAUNCH" | "LOAD" | "STOP") {
            self.disturbed.fetch_add(1, Ordering::SeqCst);
        }
        match (message.namespace.as_str(), kind) {
            (NS_DEVICE_AUTH, _) => {
                let payload = match self.behavior.on_auth {
                    // An AuthError (field 3) holding error_type 0.
                    OnAuth::Decline => vec![0x1a, 0x02, 0x08, 0x00],
                    OnAuth::Garbage => vec![0xff, 0xff, 0xff],
                    OnAuth::Answer(answer) => answer(
                        message.payload_binary.as_deref().unwrap_or_default(),
                        &self.certificate,
                    ),
                    OnAuth::Ignore | OnAuth::Close => return Vec::new(),
                };
                vec![CastMessage {
                    protocol_version: ProtocolVersion::Castv210 as i32,
                    source_id: PLATFORM.to_owned(),
                    destination_id: message.source_id.clone(),
                    namespace: NS_DEVICE_AUTH.to_owned(),
                    payload_type: PayloadType::Binary as i32,
                    payload_utf8: None,
                    payload_binary: Some(payload),
                }]
            }
            (NS_HEARTBEAT, "PING") if self.behavior.answer_ping => vec![json_message(
                PLATFORM,
                &message.source_id,
                NS_HEARTBEAT,
                json!({"type": "PONG"}),
            )],
            (NS_RECEIVER, "GET_STATUS") if self.behavior.answer_status && !self.status_silent => {
                let mut replies = vec![self.status(id)];
                if !self.behavior.opened_after_status.is_empty() {
                    self.apps = std::mem::take(&mut self.behavior.opened_after_status);
                    replies.push(self.status(0));
                }
                replies
            }
            (NS_RECEIVER, "LAUNCH") => {
                self.launches += 1;
                if !self.behavior.opened_at_launch.is_empty() {
                    self.apps = std::mem::take(&mut self.behavior.opened_at_launch);
                }
                let error = |reason: &str| {
                    json_message(
                        PLATFORM,
                        &message.source_id,
                        NS_RECEIVER,
                        json!({"type": "LAUNCH_ERROR", "requestId": id, "reason": reason}),
                    )
                };
                if let OnLaunch::StartAfter(wait) = self.behavior.on_launch {
                    thread::sleep(wait);
                }
                match &self.behavior.on_launch {
                    OnLaunch::Ignore => Vec::new(),
                    OnLaunch::IgnoreOnce if self.launches == 1 => Vec::new(),
                    OnLaunch::RefuseOnce(reason) if self.launches == 1 => vec![error(reason)],
                    OnLaunch::Refuse(reason) => vec![error(reason)],
                    OnLaunch::CancelAlways => vec![error("CANCELLED")],
                    OnLaunch::CancelOnce if self.launches == 1 => vec![error("CANCELLED")],
                    OnLaunch::CancelOnce
                    | OnLaunch::IgnoreOnce
                    | OnLaunch::RefuseOnce(_)
                    | OnLaunch::StartAfter(_)
                    | OnLaunch::Start => {
                        let session = format!("session-{}", self.launches);
                        let transport = format!("transport-{}", self.launches);
                        self.apps = vec![app(DEFAULT_MEDIA_RECEIVER, &session, &transport)];
                        vec![self.status(id)]
                    }
                }
            }
            (NS_RECEIVER, "STOP") if self.behavior.answer_stop => {
                let session = payload["sessionId"].as_str().unwrap_or("");
                self.apps
                    .retain(|app| app["sessionId"].as_str() != Some(session));
                vec![self.status(id)]
            }
            (NS_RECEIVER, "SET_VOLUME") => {
                for key in ["level", "muted"] {
                    if let Some(value) = payload["volume"].get(key) {
                        self.behavior.volume[key] = value.clone();
                    }
                }
                if let (Some(answer), Some(level)) = (
                    self.behavior.volume_answer,
                    payload["volume"]["level"].as_f64(),
                ) {
                    self.behavior.volume["level"] = json!(answer(level));
                }
                vec![self.status(id)]
            }
            (NS_MEDIA, "LOAD") => self.load(message, &payload, id),
            (NS_MEDIA, "STOP") if self.behavior.answer_media_stop => {
                self.stop_fetching.store(true, Ordering::SeqCst);
                vec![media_status(
                    &message.destination_id,
                    id,
                    self.media_session,
                    "IDLE",
                    Some("CANCELLED"),
                )]
            }
            (NS_MEDIA, "GET_STATUS")
                if self.content.is_none() && self.behavior.others_media.is_some() =>
            {
                vec![json_message(
                    &message.destination_id,
                    "*",
                    NS_MEDIA,
                    json!({
                        "type": "MEDIA_STATUS",
                        "requestId": id,
                        "status": self.behavior.others_media,
                    }),
                )]
            }
            // Before the first LOAD that starts, the app lists no media.
            (NS_MEDIA, "GET_STATUS")
                if self.app_media.is_some()
                    || (self.content.is_none()
                        && matches!(
                            self.behavior.on_media_status,
                            OnMediaStatus::Playing | OnMediaStatus::IdleUntilLoaded
                        )) =>
            {
                let session = json!(self.media_session + 100);
                let asked = payload.get("mediaSessionId");
                let entries = match self.app_media.clone().flatten() {
                    Some(content) if asked.is_none_or(|asked| *asked == session) => json!([{
                        "mediaSessionId": session,
                        "playerState": "PLAYING",
                        "media": {"contentId": content},
                    }]),
                    None if self.app_media.is_none()
                        && self.behavior.on_media_status == OnMediaStatus::IdleUntilLoaded =>
                    {
                        json!([{"mediaSessionId": session, "playerState": "IDLE"}])
                    }
                    _ => json!([]),
                };
                vec![json_message(
                    &message.destination_id,
                    &message.source_id,
                    NS_MEDIA,
                    json!({"type": "MEDIA_STATUS", "requestId": id, "status": entries}),
                )]
            }
            (NS_MEDIA, "GET_STATUS") => match self.behavior.on_media_status {
                OnMediaStatus::Playing | OnMediaStatus::Paused | OnMediaStatus::IdleUntilLoaded => {
                    self.media_polls
                        .lock()
                        .expect("media polls")
                        .push(Instant::now());
                    let mut position = self.position();
                    if self.behind.1 > 0 {
                        self.behind.1 -= 1;
                        position = (position - self.behind.0).max(0.0);
                    }
                    vec![json_message(
                        &message.destination_id,
                        "*",
                        NS_MEDIA,
                        json!({"type": "MEDIA_STATUS", "requestId": id, "status": [{
                            "mediaSessionId": self.media_session,
                            "idleReason": self.fetch_died.then_some("ERROR"),
                            "playerState": if self.fetch_died {
                                "IDLE"
                            } else if self.behavior.on_media_status == OnMediaStatus::Paused {
                                "PAUSED"
                            } else if self.buffering {
                                "BUFFERING"
                            } else {
                                "PLAYING"
                            },
                            "currentTime": position,
                            "media": self.content.as_ref().map(|content| json!({"contentId": content})),
                        }]}),
                    )]
                }
                OnMediaStatus::Empty => vec![json_message(
                    &message.destination_id,
                    &message.source_id,
                    NS_MEDIA,
                    json!({"type": "MEDIA_STATUS", "requestId": id, "status": []}),
                )],
                OnMediaStatus::DropOnce => {
                    self.behavior.on_media_status = OnMediaStatus::Playing;
                    let _ = self.commands.send(Command::DropConnection);
                    Vec::new()
                }
                OnMediaStatus::Ignore => Vec::new(),
            },
            (NS_MULTIZONE, "GET_STATUS") => match &self.behavior.members {
                Some(devices) => vec![json_message(
                    PLATFORM,
                    &message.source_id,
                    NS_MULTIZONE,
                    json!({"type": "MULTIZONE_STATUS", "requestId": id, "status": {"devices": devices}}),
                )],
                None => Vec::new(),
            },
            (NS_CONNECTION, _) => Vec::new(),
            _ => Vec::new(),
        }
    }

    fn load(&mut self, message: &CastMessage, payload: &Value, id: u64) -> Vec<CastMessage> {
        self.app_media = None;
        self.fetch_died = false;
        let transport = message.destination_id.clone();
        let content_type = payload["media"]["contentType"].as_str().unwrap_or("");
        let on_load = match &self.behavior.on_load_of {
            _ if !self.behavior.load_script.is_empty() => self.behavior.load_script.remove(0),
            Some((kind, special)) if *kind == content_type => special.clone(),
            _ => self.behavior.on_load.clone(),
        };
        if on_load == OnLoad::Ignore {
            return Vec::new();
        }
        if on_load == OnLoad::Drop {
            let _ = self.commands.send(Command::DropConnection);
            return Vec::new();
        }
        if on_load == OnLoad::DropAfterStart {
            self.media_session += 1;
            self.content = Some(payload["media"]["contentId"].clone());
            let _ = self.commands.send(Command::DropConnection);
            return Vec::new();
        }
        if on_load == OnLoad::TakeOver {
            self.apps.clear();
            return vec![self.status(0)];
        }
        if let OnLoad::Error(kind, extra) = &on_load {
            let mut reply = json!({"type": kind, "requestId": id});
            if let Some(fields) = extra.as_object() {
                for (key, value) in fields {
                    reply[key] = value.clone();
                }
            }
            return vec![json_message(&transport, "*", NS_MEDIA, reply)];
        }
        if let OnLoad::LoadedOver(ended_by, content) = on_load {
            self.app_media = Some(content.map(str::to_owned));
            if ended_by != "INTERRUPTED" {
                let reply = json!({"type": ended_by, "requestId": id});
                return vec![json_message(&transport, "*", NS_MEDIA, reply)];
            }
        }
        self.media_session += 1;
        self.content = Some(payload["media"]["contentId"].clone());
        let session = self.media_session;
        let mut replies = vec![media_status(&transport, id, session, "BUFFERING", None)];
        if let OnLoad::ReplyLate(delay) = on_load {
            let (commands, reply) = (self.commands.clone(), replies.remove(0));
            thread::spawn(move || {
                thread::sleep(delay);
                let _ = commands.send(Command::Send(reply));
            });
        }
        match on_load {
            OnLoad::IdleBeforePlaying(reason) => {
                replies.push(media_status(&transport, 0, session, "IDLE", Some(reason)));
            }
            OnLoad::LoadedOver(reason, _) => {
                replies.push(media_status(&transport, 0, session, "IDLE", Some(reason)));
            }
            OnLoad::Play | OnLoad::NeverPlay | OnLoad::ReplyLate(_) | OnLoad::IdleThenPlay => {
                if on_load == OnLoad::IdleThenPlay {
                    replies.push(media_status(&transport, 0, session, "IDLE", None));
                }
                let url = payload["media"]["contentId"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned();
                let play = !matches!(on_load, OnLoad::NeverPlay | OnLoad::ReplyLate(_));
                if play {
                    self.loaded_at = Some(Instant::now());
                    self.loads.lock().expect("loads").extend(self.loaded_at);
                    self.held = Duration::ZERO;
                    self.held_since = (self.held_share < 1.0).then(Instant::now);
                    self.scripted_hold = self.behavior.hold_position.take();
                }
                self.stop_fetching.store(false, Ordering::SeqCst);
                let stop = Arc::clone(&self.stop_fetching);
                let cut = Arc::clone(&self.stream_cut);
                let fetches = Arc::clone(&self.fetches);
                let commands = self.commands.clone();
                let pace = self.behavior.read_pace;
                let playing_position = self.behavior.playing_position;
                let rate = Arc::clone(&self.play_rate);
                thread::spawn(move || {
                    fetch(&url, &fetches, &stop, &cut, pace, &rate, || {
                        if play {
                            let playing = json_message(
                                &transport,
                                "*",
                                NS_MEDIA,
                                json!({"type": "MEDIA_STATUS", "requestId": 0, "status": [{
                                    "mediaSessionId": session,
                                    "playerState": "PLAYING",
                                    "currentTime": playing_position,
                                }]}),
                            );
                            let _ = commands.send(Command::Send(playing));
                        }
                    })
                });
            }
            _ => {}
        }
        replies
    }
}

/// GETs `url` as the device would, records what came back and calls
/// `on_first_audio` once the headers and the first chunk arrived. With a
/// `pace`, reads no faster than that fraction of a WAV stream's byte rate.
fn fetch(
    url: &str,
    fetches: &Mutex<Vec<Fetch>>,
    stop: &AtomicBool,
    cut: &AtomicBool,
    pace: Option<f64>,
    play_rate: &AtomicU64,
    on_first_audio: impl FnOnce(),
) {
    const WAV_BYTES_PER_SECOND: f64 = 192_000.0;
    let Some((address, path)) = http::split_url(url) else {
        return;
    };
    let Ok(mut stream) = http::request(
        address,
        &format!("GET {path} HTTP/1.1\r\nHost: device\r\n\r\n"),
    ) else {
        return;
    };
    let index = {
        let mut fetches = fetches.lock().expect("fetches");
        fetches.push(Fetch::default());
        fetches.len() - 1
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let mut data = Vec::new();
    let mut head_done = false;
    let mut notify = Some(on_first_audio);
    let mut buffer = [0u8; 8192];
    let started = Instant::now();
    let mut taken = 0usize;
    let mut was_cut = false;
    let mut played: Option<(Instant, f64)> = None;
    while !stop.load(Ordering::SeqCst) {
        if cut.load(Ordering::SeqCst) {
            was_cut = true;
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        if was_cut {
            was_cut = false;
            let mut all = vec![0u8; 16 << 20];
            let held = stream.peek(&mut all).unwrap_or(0);
            fetches.lock().expect("fetches")[index].held_after_cut = Some(held);
        }
        let mut room = buffer.len();
        if let Some(pace) = pace {
            let allowed = (started.elapsed().as_secs_f64() * pace * WAV_BYTES_PER_SECOND) as usize;
            room = room.min(allowed.saturating_sub(taken));
            if room == 0 {
                thread::sleep(Duration::from_millis(5));
                continue;
            }
        }
        let rate = f64::from_bits(play_rate.load(Ordering::SeqCst));
        if !rate.is_nan() {
            let now = Instant::now();
            let (since, budget) = played.get_or_insert((now, taken as f64));
            *budget += now.duration_since(*since).as_secs_f64() * rate * WAV_BYTES_PER_SECOND;
            *since = now;
            room = room.min((*budget as usize).saturating_sub(taken));
            if room == 0 {
                thread::sleep(Duration::from_millis(5));
                continue;
            }
        }
        let count = match http::read_timed(&mut stream, &mut buffer[..room]) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(_) => break,
        };
        taken += count;
        let mut fetches = fetches.lock().expect("fetches");
        let record = &mut fetches[index];
        if head_done {
            record.received += count;
            if record.body.len() < 4 << 20 {
                record.body.extend_from_slice(&buffer[..count]);
            }
        } else {
            data.extend_from_slice(&buffer[..count]);
            if let Some(end) = http::head_end(&data) {
                head_done = true;
                record.head = String::from_utf8_lossy(&data[..end]).into_owned();
                record.body = data[end + 4..].to_vec();
                record.received = record.body.len();
            }
        }
        // The WAV header chunk and one block of audio.
        if record.body.len() > 100
            && let Some(notify) = notify.take()
        {
            drop(fetches);
            notify();
        }
    }
    fetches.lock().expect("fetches")[index].ended = true;
}

/// The fake's TCP side under TLS, reading through [`http::read_timed`]: a
/// lost byte would break the TLS stream and drop the connection.
struct PeekedTcp(TcpStream);

impl Read for PeekedTcp {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        http::read_timed(&mut self.0, buffer)
    }
}

impl Write for PeekedTcp {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.0.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Serves one connection; true when the device should shut down.
fn serve(
    tcp: TcpStream,
    config: &Arc<ServerConfig>,
    device: &mut Device,
    log: &Mutex<Vec<CastMessage>>,
    suites: &Mutex<Vec<CipherSuite>>,
    commands: &mpsc::Receiver<Command>,
) -> bool {
    let _ = tcp.set_read_timeout(Some(Duration::from_millis(10)));
    let Ok(connection) = ServerConnection::new(Arc::clone(config)) else {
        return false;
    };
    let mut stream = StreamOwned::new(connection, PeekedTcp(tcp));
    let mut reader = FrameReader::new();
    let mut buffer = vec![0u8; 16 * 1024];
    let mut stalled = false;
    device.status_silent = false;
    let mut suite_recorded = false;
    let mut last_ping = Instant::now();
    // The oldest PING since the last PONG: a device thread starved of the CPU
    // sent none, so its own wait is not the sender's silence.
    let mut unanswered: Option<Instant> = None;
    loop {
        if !suite_recorded
            && !stream.conn.is_handshaking()
            && let Some(suite) = stream.conn.negotiated_cipher_suite()
        {
            suites.lock().expect("suites").push(suite.suite());
            suite_recorded = true;
        }
        if let Some((every, _)) = device.behavior.device_ping
            && last_ping.elapsed() >= every
        {
            last_ping = Instant::now();
            unanswered.get_or_insert(last_ping);
            let ping = json_message(PLATFORM, SENDER, NS_HEARTBEAT, json!({"type": "PING"}));
            write(&mut stream, &ping);
        }
        loop {
            match commands.try_recv() {
                Ok(Command::Send(message)) => write(&mut stream, &message),
                Ok(Command::SendRaw(bytes)) => {
                    let _ = stream.write_all(&bytes);
                    let _ = stream.flush();
                }
                Ok(Command::TakeOver) => {
                    device.apps.clear();
                    let status = device.status(0);
                    write(&mut stream, &status);
                }
                Ok(Command::Broadcast) => {
                    let status = device.status(0);
                    write(&mut stream, &status);
                }
                Ok(Command::ClearApps) => device.apps.clear(),
                Ok(Command::ForgetLevel) => {
                    if let Some(volume) = device.behavior.volume.as_object_mut() {
                        volume.remove("level");
                    }
                }
                Ok(Command::FixVolume) => {
                    device.behavior.volume["controlType"] = json!("fixed");
                }
                Ok(Command::AppMedia(media)) => device.app_media = Some(media),
                Ok(Command::FetchDied) => device.fetch_died = true,
                Ok(Command::SetVolume(level, muted)) => {
                    device.behavior.volume["level"] = json!(level);
                    device.behavior.volume["muted"] = json!(muted);
                }
                Ok(Command::DropOnVolume(clear_apps)) => device.drop_on_volume = Some(clear_apps),
                Ok(Command::SetApps(apps)) => device.apps = apps,
                Ok(Command::SetFlags(active_input, standby)) => {
                    device.behavior.active_input = active_input;
                    device.behavior.standby = standby;
                }
                Ok(Command::Stall) => stalled = true,
                Ok(Command::Pause(time)) => thread::sleep(time),
                Ok(Command::SilenceStatus) => device.status_silent = true,
                Ok(Command::HoldPosition) => {
                    device.held_since.get_or_insert_with(Instant::now);
                    device.held_share = 1.0;
                }
                Ok(Command::ReleasePosition) => {
                    if let Some(since) = device.held_since.take() {
                        device.held += since.elapsed().mul_f64(device.held_share);
                    }
                }
                Ok(Command::PlayAt(rate)) => {
                    if let Some(since) = device.held_since.take() {
                        device.held += since.elapsed().mul_f64(device.held_share);
                    }
                    device.held_share = 1.0 - rate;
                    if rate < 1.0 {
                        device.held_since = Some(Instant::now());
                    }
                    device.play_rate.store(rate.to_bits(), Ordering::SeqCst);
                }
                Ok(Command::Behind(by, answers)) => device.behind = (by, answers),
                Ok(Command::Buffering(on)) => device.buffering = on,
                Ok(Command::DropConnection) => {
                    let _ = stream.sock.0.shutdown(std::net::Shutdown::Both);
                    return false;
                }
                Ok(Command::MoveToIpv6) => {
                    device.ipv4_closed = true;
                    let _ = stream.sock.0.shutdown(std::net::Shutdown::Both);
                    return false;
                }
                Ok(Command::Disconnect) | Err(mpsc::TryRecvError::Disconnected) => {
                    stream.conn.send_close_notify();
                    let _ = stream.flush();
                    return true;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if stalled {
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        match stream.read(&mut buffer) {
            Ok(0) => return false,
            Ok(count) => {
                reader.push(&buffer[..count]);
                while let Ok(Some(message)) = reader.next_message() {
                    if message.namespace == NS_HEARTBEAT
                        && message
                            .payload_utf8
                            .as_deref()
                            .is_some_and(|text| text.contains("\"PONG\""))
                    {
                        unanswered = None;
                    }
                    log.lock().expect("log").push(message.clone());
                    if message.namespace == NS_DEVICE_AUTH
                        && matches!(device.behavior.on_auth, OnAuth::Close)
                    {
                        let _ = stream.sock.0.shutdown(std::net::Shutdown::Both);
                        return false;
                    }
                    if message
                        .payload_utf8
                        .as_deref()
                        .is_some_and(|text| text.contains("\"SET_VOLUME\""))
                        && let Some(clear_apps) = device.drop_on_volume.take()
                    {
                        if clear_apps {
                            device.apps.clear();
                        }
                        let _ = stream.sock.0.shutdown(std::net::Shutdown::Both);
                        return false;
                    }
                    for reply in device.answer(&message) {
                        write(&mut stream, &reply);
                    }
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return false,
        }
        // After the read, so a PONG that waited out a starved device thread counts.
        if let Some((_, close_after)) = device.behavior.device_ping
            && unanswered.is_some_and(|since| since.elapsed() > close_after)
        {
            let _ = stream.sock.0.shutdown(std::net::Shutdown::Both);
            return false;
        }
    }
}

fn write(stream: &mut StreamOwned<ServerConnection, PeekedTcp>, message: &CastMessage) {
    let frame = encode_frame(message).expect("frame");
    let _ = stream.write_all(&frame);
    let _ = stream.flush();
}

/// One RSA 2048 key in PKCS#8 for every fake device of a test binary, made
/// once since generating it takes a while.
fn rsa_pkcs8() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let key = rsa::PrivateKey::new(&mut getrandom::SysRng, 2048).expect("RSA key");
        key.to_pkcs8_der().expect("PKCS#8").as_bytes().to_vec()
    })
}
