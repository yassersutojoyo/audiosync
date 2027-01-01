//! The graph thread, `audiosync-pw-graph`: one connection that follows the
//! registry for the outputs and inputs, the default devices, each output's
//! own mute and volume, and the apps' streams and links. The controller
//! reads a copy of the [`Graph`] and never waits for the daemon; volume
//! fixes the user clicks reach the thread through a PipeWire channel. Each
//! connection also keeps AudioSync's own null sink, the default sink while
//! the whole system streams (S477), which [`SinkDefaults`] moves.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::client::{Client as ClientProxy, ClientChangeMask, ClientListener};
use pw::device::{Device as DeviceProxy, DeviceListener};
use pw::metadata::{Metadata, MetadataListener};
use pw::node::{Node as NodeProxy, NodeChangeMask, NodeListener, NodeState};
use pw::permissions::PermissionFlags;
use pw::spa;
use pw::spa::param::ParamType;
use pw::spa::param::audio::AudioInfoRaw;
use pw::spa::pod::deserialize::PodDeserializer;
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::pod::{Object, Pod, Property, Value, ValueArray};
use pw::spa::utils::SpaTypes;
use pw::spa::utils::dict::DictRef;
use pw::spa::utils::result::AsyncSeq;
use pw::types::ObjectType;

use super::graph::{self, Graph, Kind, OWN_SINK, SINK_CLASS};
use crate::audio::backend::BackendError;
use crate::audio::backend::OutputKind;
use crate::audio::default_output::{Candidate, DefaultEndpoints, Role};
use crate::audio::routing::EndpointVolume;
use crate::debug_log::DebugLog;

/// How long the first full listing may take.
const SYNC_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a default sink set through the metadata may take to read back.
const DEFAULT_READ_BACK: Duration = Duration::from_secs(2);

/// How long a default set may go untold before it is read afresh, once.
const READ_AFRESH_AFTER: Duration = Duration::from_millis(500);

/// How long the window waits for the defaults read afresh, under half of the
/// 500 ms between two looks; a later answer still reaches the graph.
const ASK_LIMIT: Duration = Duration::from_millis(200);

/// How often the graph thread looks at its connection, and tries a new one
/// once the daemon is gone.
const RECONNECT_INTERVAL: Duration = Duration::from_secs(1);

/// The node name in a `default.audio.*` metadata value, `{ "name": "..." }`.
pub fn default_name(value: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(value).ok()?;
    value.get("name")?.as_str().map(str::to_owned)
}

/// A dictionary's entries, owned.
pub fn owned(props: &DictRef) -> BTreeMap<String, String> {
    props
        .iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

/// The graph kind of a registry object type.
pub fn kind(type_: &ObjectType) -> Option<Kind> {
    match type_ {
        ObjectType::Node => Some(Kind::Node),
        ObjectType::Port => Some(Kind::Port),
        ObjectType::Link => Some(Kind::Link),
        ObjectType::Client => Some(Kind::Client),
        _ => None,
    }
}

/// A client bound to follow its properties.
pub struct FollowedClient {
    _proxy: ClientProxy,
    _listener: ClientListener,
}

/// Binds client `global` and hands its properties to `changed` each time
/// they change: the registry's copy is taken when the client connects,
/// before the PulseAudio server names the app's process.
pub fn follow_client(
    registry: &pw::registry::RegistryRc,
    global: &pw::registry::GlobalObject<&DictRef>,
    changed: impl Fn(BTreeMap<String, String>) + 'static,
) -> Option<FollowedClient> {
    let proxy: ClientProxy = registry.bind(global).ok()?;
    let listener = proxy
        .add_listener_local()
        .info(move |info| {
            if info.change_mask().contains(ClientChangeMask::PROPS)
                && let Some(props) = info.props()
            {
                changed(owned(props));
            }
        })
        .register();
    Some(FollowedClient {
        _proxy: proxy,
        _listener: listener,
    })
}

/// A node followed for its info, which lives while this does.
pub struct FollowedNode {
    _proxy: NodeProxy,
    _listener: NodeListener,
}

/// Binds node `global` and hands its info's properties to `changed` each
/// time they change: the registry's copy lacks some, `node.link-group` among
/// them.
pub fn follow_node(
    registry: &pw::registry::RegistryRc,
    global: &pw::registry::GlobalObject<&DictRef>,
    changed: impl Fn(BTreeMap<String, String>) + 'static,
) -> Option<FollowedNode> {
    let proxy: NodeProxy = registry.bind(global).ok()?;
    let listener = proxy
        .add_listener_local()
        .info(move |info| {
            if info.change_mask().contains(NodeChangeMask::PROPS)
                && let Some(props) = info.props()
            {
                changed(owned(props));
            }
        })
        .register();
    Some(FollowedNode {
        _proxy: proxy,
        _listener: listener,
    })
}

/// How far the looks at one mismatch of the configured and the told default
/// got. It is asked about once, since a new binding can cost others a notice.
#[derive(Clone, Copy, Default, PartialEq)]
enum Mismatch {
    #[default]
    Unseen,
    SeenOnce,
    Asked,
}

/// What the controller shares with the graph thread.
#[derive(Default)]
struct Shared {
    graph: Mutex<Graph>,
    synced: AtomicBool,
    outputs_changed: AtomicBool,
    /// A capture stream started recording a source (S514).
    new_recording: AtomicBool,
    failed: AtomicBool,
    watched: Mutex<BTreeSet<String>>,
    volume_changes: Mutex<BTreeSet<String>>,
    /// The node name `default.configured.audio.sink` holds: the user's
    /// choice, or S477's move.
    configured_sink: Mutex<Option<String>>,
    mismatch: Mutex<Mismatch>,
    /// The active route of each device's card profile devices.
    routes: Mutex<HashMap<(u32, i32), i32>>,
}

impl Shared {
    fn note_outputs(&self) {
        if !self.outputs_changed.swap(true, Ordering::AcqRel)
            && let Some(wake) = WAKE.get()
        {
            wake();
        }
    }
}

static WAKE: OnceLock<fn()> = OnceLock::new();

static RECORDING_WAKE: OnceLock<fn()> = OnceLock::new();

/// Has `wake` called on the graph thread when a capture stream starts
/// recording a source and none was waiting to be taken (S514). The first
/// call wins.
#[cfg_attr(test, allow(dead_code))]
pub fn on_new_recording(wake: fn()) {
    let _ = RECORDING_WAKE.set(wake);
}

/// Marks a capture stream that started recording a source in `graph`,
/// and wakes the controller for it (S514).
fn note_recording(shared: &Shared, graph: &mut Graph) {
    if graph.take_new_recording()
        && !shared.new_recording.swap(true, Ordering::AcqRel)
        && let Some(wake) = RECORDING_WAKE.get()
    {
        wake();
    }
}

/// Has `wake` called on the graph thread when the outputs or the default one
/// change and no change was waiting to be taken (S473). The first call wins.
#[cfg_attr(test, allow(dead_code))]
pub fn on_outputs_changed(wake: fn()) {
    let _ = WAKE.set(wake);
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Called on the graph thread after each change of a followed output.
static ON_CHANGE: OnceLock<fn()> = OnceLock::new();

/// Has `notify` called after each change, so the gains follow at once
/// (S501); only the first call counts.
#[cfg_attr(test, allow(dead_code))]
pub fn on_volume_change(notify: fn()) {
    let _ = ON_CHANGE.set(notify);
}

/// A change to an output's own volume.
enum Change {
    Mute(bool),
    Level(f32),
}

enum Command {
    SetVolume {
        node: String,
        change: Change,
        reply: mpsc::Sender<Result<(), BackendError>>,
    },
    /// `None` clears the configured default sink.
    SetDefault {
        sink: Option<String>,
        reply: mpsc::Sender<Result<(), BackendError>>,
    },
    Target {
        node: u32,
        sink: Option<String>,
    },
    /// Answered with whether the default sink read was another than the one told.
    AskDefaults {
        reply: mpsc::Sender<bool>,
    },
    Stop,
}

/// The running graph thread. Dropping it stops the thread.
pub struct Registry {
    shared: Arc<Shared>,
    commands: pw::channel::Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Registry {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Registry {
    /// Starts the graph thread and waits, up to a few seconds, for the
    /// first full listing.
    pub fn start() -> Result<Registry, BackendError> {
        let shared = Arc::new(Shared::default());
        let (commands, receiver) = pw::channel::channel();
        let (ready, ready_receiver) = mpsc::channel();
        let thread_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("audiosync-pw-graph".to_owned())
            .spawn(move || {
                if let Err(error) = serve(&thread_shared, receiver, ready.clone()) {
                    thread_shared.failed.store(true, Ordering::Release);
                    let _ = ready.send(Err(error));
                }
            })
            .map_err(|error| BackendError::System {
                call: "std::thread::spawn",
                code: error.raw_os_error().unwrap_or(0),
            })?;
        let registry = Registry {
            shared,
            commands,
            thread: Some(thread),
        };
        match ready_receiver.recv_timeout(SYNC_TIMEOUT) {
            Ok(Ok(())) => Ok(registry),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(BackendError::NotResponding),
        }
    }

    /// A copy of the graph; [`BackendError::NotResponding`] before the
    /// first full listing came, and [`BackendError::ServiceNotRunning`]
    /// once the daemon went away.
    pub fn graph(&self) -> Result<Graph, BackendError> {
        copy(&self.shared)
    }

    /// Points stream `node` at `sink`, or with `None` lets it follow the
    /// default sink again (S487).
    pub fn target(&self, node: u32, sink: Option<&str>) {
        let _ = self.commands.send(Command::Target {
            node,
            sink: sink.map(str::to_owned),
        });
    }

    /// The default sink's seam for S469's switch, as S477 moves it.
    pub fn sink_defaults(&self, log: DebugLog) -> SinkDefaults {
        SinkDefaults {
            log,
            shared: Arc::clone(&self.shared),
            commands: self.commands.clone(),
        }
    }

    pub fn take_outputs_changed(&self) -> bool {
        self.shared.outputs_changed.swap(false, Ordering::AcqRel)
    }

    pub fn take_new_recording(&self) -> bool {
        self.shared.new_recording.swap(false, Ordering::AcqRel)
    }

    pub fn watch(&self, id: &str) {
        locked(&self.shared.watched).insert(id.to_owned());
    }

    pub fn unwatch(&self, id: &str) {
        locked(&self.shared.watched).remove(id);
        locked(&self.shared.volume_changes).remove(id);
    }

    pub fn volume_changes(&self) -> Vec<String> {
        std::mem::take(&mut *locked(&self.shared.volume_changes))
            .into_iter()
            .collect()
    }

    /// The active route of output `id`, the jack or port it plays through.
    pub fn route(&self, id: &str) -> Option<i32> {
        let device = card_device(self.graph().ok()?.named(id)?.1)?;
        locked(&self.shared.routes).get(&device).copied()
    }

    pub fn volume(&self, id: &str) -> Result<EndpointVolume, BackendError> {
        self.graph()?.volume(id)
    }

    pub fn loudest(&self, id: &str) -> Result<f32, BackendError> {
        let graph = self.graph()?;
        let (_, node) = graph.named(id).ok_or(BackendError::DeviceGone)?;
        Ok(node.loudest)
    }

    fn set_volume(&self, id: &str, change: Change) -> Result<(), BackendError> {
        let (reply, answer) = mpsc::channel();
        self.commands
            .send(Command::SetVolume {
                node: id.to_owned(),
                change,
                reply,
            })
            .map_err(|_| BackendError::ServiceNotRunning)?;
        answer
            .recv_timeout(SYNC_TIMEOUT)
            .map_err(|_| BackendError::NotResponding)?
    }

    pub fn set_level(&self, id: &str, level: f32) -> Result<(), BackendError> {
        self.set_volume(id, Change::Level(level))
    }

    pub fn set_mute(&self, id: &str, muted: bool) -> Result<(), BackendError> {
        self.set_volume(id, Change::Mute(muted))
    }
}

/// A node the thread bound: its proxy, its listener, and its channels'
/// balance.
struct Bound {
    proxy: NodeProxy,
    _listener: NodeListener,
    balance: Rc<RefCell<graph::Balance>>,
}

/// The mute and channel volumes in a `Props` param, when it has them.
fn read_props(param: &Pod) -> Option<(Option<bool>, Option<Vec<f32>>)> {
    let (_, Value::Object(object)) =
        PodDeserializer::deserialize_any_from(param.as_bytes()).ok()?
    else {
        return None;
    };
    let mut mute = None;
    let mut volumes = None;
    for property in object.properties {
        match (property.key, property.value) {
            (spa::sys::SPA_PROP_mute, Value::Bool(value)) => mute = Some(value),
            (spa::sys::SPA_PROP_channelVolumes, Value::ValueArray(ValueArray::Float(values))) => {
                volumes = Some(values);
            }
            _ => {}
        }
    }
    (mute.is_some() || volumes.is_some()).then_some((mute, volumes))
}

/// A `Props` param that sets `property`, serialized.
fn props_param(property: Property) -> Option<Vec<u8>> {
    let object = Value::Object(Object {
        type_: SpaTypes::ObjectParamProps.as_raw(),
        id: ParamType::Props.as_raw(),
        properties: vec![property],
    });
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &object)
        .ok()
        .map(|(cursor, _)| cursor.into_inner())
}

fn copy(shared: &Shared) -> Result<Graph, BackendError> {
    if shared.failed.load(Ordering::Acquire) {
        return Err(BackendError::ServiceNotRunning);
    }
    if !shared.synced.load(Ordering::Acquire) {
        return Err(BackendError::NotResponding);
    }
    Ok(locked(&shared.graph).clone())
}

/// The default sink as S469's switch reads and moves it (S477): the
/// configured one, else the one in use, set through the `default`
/// metadata on the graph thread. Both roles are the one default sink.
pub struct SinkDefaults {
    log: DebugLog,
    shared: Arc<Shared>,
    commands: pw::channel::Sender<Command>,
}

impl SinkDefaults {
    fn graph(&self) -> Result<Graph, String> {
        copy(&self.shared).map_err(|error| error.to_string())
    }

    fn configured(&self) -> Result<Option<String>, String> {
        let graph = self.graph()?;
        let name = locked(&self.shared.configured_sink).clone();
        let name = name.or_else(|| graph.default_sink.clone());
        Ok(name.map(|name| graph.listed_name(name)))
    }

    /// Writes the configured default sink, or clears it with `None`, and
    /// waits up to [`DEFAULT_READ_BACK`] until `done` holds of the default.
    fn write(&self, sink: Option<&str>, done: impl Fn(Option<&str>) -> bool) -> Result<(), String> {
        *locked(&self.shared.mismatch) = Mismatch::Unseen;
        let (reply, answer) = mpsc::channel();
        self.commands
            .send(Command::SetDefault {
                sink: sink.map(str::to_owned),
                reply,
            })
            .map_err(|_| BackendError::ServiceNotRunning.to_string())?;
        answer
            .recv_timeout(SYNC_TIMEOUT)
            .map_err(|_| BackendError::NotResponding.to_string())?
            .map_err(|error| error.to_string())?;
        let written = Instant::now();
        // PipeWire may never tell of it ([`follow_defaults`]).
        let mut untold = Some(mpsc::channel().0);
        while !done(self.configured()?.as_deref()) && written.elapsed() < DEFAULT_READ_BACK {
            if written.elapsed() >= READ_AFRESH_AFTER
                && let Some(reply) = untold.take()
            {
                let _ = self.commands.send(Command::AskDefaults { reply });
                self.log
                    .log(|| "default output: a default set wasn't told, read afresh".to_owned());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }
}

impl DefaultEndpoints for SinkDefaults {
    fn default_id(&mut self, _role: Role) -> Result<Option<String>, String> {
        self.configured()
    }

    fn set_default(&mut self, id: &str, _role: Role) -> Result<(), String> {
        if self.configured()?.as_deref() == Some(id) {
            return Ok(());
        }
        self.write(Some(id), |now| now == Some(id))
    }

    fn is_configured(&mut self) -> Option<bool> {
        Some(locked(&self.shared.configured_sink).is_some())
    }

    /// PipeWire may never tell of the move to the own sink ([`follow_defaults`]).
    fn ask_again(&mut self) -> bool {
        let configured = locked(&self.shared.configured_sink).clone();
        let told = locked(&self.shared.graph).default_sink.clone();
        if configured.as_deref() != Some(OWN_SINK) || told.is_none_or(|told| told == OWN_SINK) {
            return false;
        }
        let mut mismatch = locked(&self.shared.mismatch);
        let looks = *mismatch;
        *mismatch = match looks {
            Mismatch::Unseen => Mismatch::SeenOnce,
            _ => Mismatch::Asked,
        };
        drop(mismatch);
        let (reply, answer) = mpsc::channel();
        looks == Mismatch::SeenOnce
            && self.commands.send(Command::AskDefaults { reply }).is_ok()
            && answer.recv_timeout(ASK_LIMIT).unwrap_or(false)
    }

    /// Done once the session manager uses another sink than the own one.
    fn clear_default(&mut self) -> Result<(), String> {
        self.write(None, |now| now != Some(OWN_SINK))
    }

    /// Every listed sink, each other virtual one counted as listened to
    /// since its monitor may pass the sound on, and the own sink.
    fn endpoints(&mut self) -> Result<Vec<Candidate>, String> {
        let graph = self.graph()?;
        let mut candidates: Vec<Candidate> = graph
            .listing()
            .endpoints
            .into_iter()
            .map(|endpoint| Candidate {
                listened: endpoint.kind == OutputKind::Virtual,
                relayed: false,
                communications: false,
                kind: endpoint.kind,
                id: endpoint.id,
                vb_cable: false,
                channels: None,
                oem_channels: None,
                form_factor: None,
            })
            .collect();
        if graph.named(OWN_SINK).is_some() {
            candidates.push(Candidate {
                id: OWN_SINK.to_owned(),
                kind: OutputKind::Virtual,
                listened: false,
                relayed: false,
                communications: false,
                vb_cable: false,
                channels: None,
                oem_channels: None,
                form_factor: None,
            });
        }
        Ok(candidates)
    }

    fn call_output(&mut self, _listed: &[Candidate]) -> Option<String> {
        self.graph().ok()?.call_sink()
    }
}

/// The one global of a kind the thread binds, such as the `default`
/// metadata: bound while none is held, and let go when its global goes, so
/// the one a restarted session manager makes is bound in turn.
struct Slot<T> {
    held: Option<(u32, T)>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Slot { held: None }
    }
}

impl<T> Slot<T> {
    fn is_free(&self) -> bool {
        self.held.is_none()
    }

    fn hold(&mut self, id: u32, value: T) {
        self.held = Some((id, value));
    }

    /// Lets go of what it holds when that is global `id`; whether it did.
    fn removed(&mut self, id: u32) -> bool {
        let held = self.held.as_ref().is_some_and(|(held, _)| *held == id);
        if held {
            self.held = None;
        }
        held
    }
}

/// A fresh read of the defaults on its way.
struct Asked {
    seq: AsyncSeq,
    /// Whether the new binding told another default sink.
    seen: Rc<Cell<bool>>,
    reply: mpsc::Sender<bool>,
}

/// One connection to the daemon and what the thread follows through it.
/// The fields drop in order: the listeners, then the proxies, then the
/// connection.
struct Session {
    _core_listener: pw::core::Listener,
    _registry_listener: pw::registry::Listener,
    bound: Rc<RefCell<HashMap<u32, Bound>>>,
    devices: Rc<RefCell<HashMap<u32, Routes>>>,
    _clients: Rc<RefCell<HashMap<u32, FollowedClient>>>,
    defaults: Rc<RefCell<Slot<(Metadata, MetadataListener)>>>,
    asked: Rc<RefCell<Option<Asked>>>,
    _own_sink: Option<NodeProxy>,
    registry: pw::registry::RegistryRc,
    core: pw::core::CoreRc,
    /// Whether the connection is gone.
    lost: Rc<Cell<bool>>,
}

/// Runs the graph thread: a connection to the daemon, and a new one each
/// [`RECONNECT_INTERVAL`] once it is gone, until the stop command comes.
/// An `Err` is a failure before the first connection.
fn serve(
    shared: &Arc<Shared>,
    commands: pw::channel::Receiver<Command>,
    ready: mpsc::Sender<Result<(), BackendError>>,
) -> Result<(), BackendError> {
    pw::init();
    let main_loop =
        pw::main_loop::MainLoopRc::new(None).map_err(|_| BackendError::ServiceNotRunning)?;
    let context = pw::context::ContextRc::new(&main_loop, None)
        .map_err(|_| BackendError::ServiceNotRunning)?;
    let session = Rc::new(RefCell::new(Some(connect(&context, shared, &ready)?)));

    let keeper = main_loop.loop_().add_timer({
        let session = Rc::clone(&session);
        let shared = Arc::clone(shared);
        move |_| {
            let Ok(mut current) = session.try_borrow_mut() else {
                return;
            };
            if current.as_ref().is_some_and(|held| held.lost.get()) {
                *current = None;
            }
            if current.is_none() {
                *current = connect(&context, &shared, &ready).ok();
            }
        }
    });
    let _ = keeper.update_timer(Some(RECONNECT_INTERVAL), Some(RECONNECT_INTERVAL));

    let _commands = commands.attach(main_loop.loop_(), {
        let main_loop = main_loop.clone();
        let shared = Arc::clone(shared);
        let session = Rc::clone(&session);
        move |command| match command {
            Command::Stop => main_loop.quit(),
            Command::SetVolume {
                node,
                change,
                reply,
            } => {
                let written = match session.try_borrow().as_deref() {
                    Ok(Some(held)) if !held.lost.get() => set_volume(
                        &shared,
                        &held.bound.borrow(),
                        &held.devices.borrow(),
                        &node,
                        &change,
                    ),
                    _ => Err(BackendError::ServiceNotRunning),
                };
                let _ = reply.send(written);
            }
            Command::Target { node, sink } => {
                if let Ok(Some(held)) = session.try_borrow().as_deref()
                    && !held.lost.get()
                {
                    set_target(&held.defaults.borrow(), node, sink.as_deref());
                }
            }
            Command::AskDefaults { reply } => {
                if let Ok(Some(held)) = session.try_borrow().as_deref()
                    && !held.lost.get()
                {
                    ask_defaults(held, &shared, reply);
                }
            }
            Command::SetDefault { sink, reply } => {
                let written = match session.try_borrow().as_deref() {
                    Ok(Some(held)) if !held.lost.get() => {
                        set_default(&held.defaults.borrow(), sink.as_deref())
                    }
                    _ => Err(BackendError::ServiceNotRunning),
                };
                let _ = reply.send(written);
            }
        }
    });
    main_loop.run();
    drop(keeper);
    session.borrow_mut().take();
    Ok(())
}

/// Connects to the daemon and follows its registry into `shared`'s graph,
/// which starts empty again: the IDs of an earlier connection mean nothing
/// to a restarted daemon. The graph counts as listed, and `ready` hears of
/// it, once the proxies bound for the first listing answered.
fn connect(
    context: &pw::context::ContextRc,
    shared: &Arc<Shared>,
    ready: &mpsc::Sender<Result<(), BackendError>>,
) -> Result<Session, BackendError> {
    let core = context
        .connect_rc(None)
        .map_err(|_| BackendError::ServiceNotRunning)?;
    let registry = core
        .get_registry_rc()
        .map_err(|_| BackendError::ServiceNotRunning)?;
    *locked(&shared.graph) = Graph::default();

    let bound: Rc<RefCell<HashMap<u32, Bound>>> = Rc::default();
    let devices: Rc<RefCell<HashMap<u32, Routes>>> = Rc::default();
    let clients: Rc<RefCell<HashMap<u32, FollowedClient>>> = Rc::default();
    let defaults: Rc<RefCell<Slot<(Metadata, MetadataListener)>>> = Rc::default();
    let asked: Rc<RefCell<Option<Asked>>> = Rc::default();
    let lost = Rc::new(Cell::new(false));

    let registry_listener = registry
        .add_listener_local()
        .global({
            let registry = registry.clone();
            let shared = Arc::clone(shared);
            let bound = Rc::clone(&bound);
            let devices = Rc::clone(&devices);
            let clients = Rc::clone(&clients);
            let defaults = Rc::clone(&defaults);
            move |global| {
                let Some(props) = global.props else { return };
                if global.type_ == ObjectType::Device {
                    if let Some(routes) = follow_routes(&registry, global, &shared) {
                        devices.borrow_mut().insert(global.id, routes);
                    }
                    return;
                }
                if global.type_ == ObjectType::Metadata {
                    let wanted = props.get("metadata.name") == Some("default")
                        && defaults.borrow().is_free();
                    let seen = Rc::default();
                    if wanted
                        && let Some(followed) = follow_defaults(&registry, global, &shared, seen)
                    {
                        defaults.borrow_mut().hold(global.id, followed);
                    }
                    return;
                }
                let Some(kind) = kind(&global.type_) else {
                    return;
                };
                let props = owned(props);
                let class = props.get("media.class").cloned().unwrap_or_default();
                let mut graph = locked(&shared.graph);
                let outputs = graph.add(global.id, kind, props);
                note_recording(&shared, &mut graph);
                drop(graph);
                if outputs {
                    shared.note_outputs();
                }
                if kind == Kind::Client {
                    let id = global.id;
                    let shared = Arc::clone(&shared);
                    let followed = follow_client(&registry, global, move |props| {
                        locked(&shared.graph).add(id, Kind::Client, props);
                    });
                    if let Some(followed) = followed {
                        clients.borrow_mut().insert(id, followed);
                    }
                    return;
                }
                if kind == Kind::Node
                    && graph::follows_state(&class)
                    && let Some(node) = bind_node(&registry, global, &shared, class == SINK_CLASS)
                {
                    bound.borrow_mut().insert(global.id, node);
                }
            }
        })
        .global_remove({
            let shared = Arc::clone(shared);
            let bound = Rc::clone(&bound);
            let devices = Rc::clone(&devices);
            let clients = Rc::clone(&clients);
            let defaults = Rc::clone(&defaults);
            move |id| {
                bound.borrow_mut().remove(&id);
                devices.borrow_mut().remove(&id);
                locked(&shared.routes).retain(|(device, _), _| *device != id);
                clients.borrow_mut().remove(&id);
                defaults.borrow_mut().removed(id);
                if locked(&shared.graph).remove(id) {
                    shared.note_outputs();
                }
            }
        })
        .register();

    // The first `done` follows the registry's globals; the second follows
    // what the proxies bound for them sent, such as the default output.
    let pending = Rc::new(Cell::new((
        core.sync(0).map_err(|_| BackendError::ServiceNotRunning)?,
        false,
    )));
    let core_listener = core
        .add_listener_local()
        .done({
            let shared = Arc::clone(shared);
            let ready = ready.clone();
            let core = core.clone();
            let asked = Rc::clone(&asked);
            move |id, seq| {
                if let Some(asked) = asked.borrow_mut().take_if(|asked| asked.seq == seq) {
                    let _ = asked.reply.send(asked.seen.get());
                }
                let (expected, bound) = pending.get();
                if id != pw::core::PW_ID_CORE || seq != expected {
                    return;
                }
                if bound {
                    shared.synced.store(true, Ordering::Release);
                    shared.failed.store(false, Ordering::Release);
                    shared.note_outputs();
                    let _ = ready.send(Ok(()));
                } else if let Ok(next) = core.sync(0) {
                    pending.set((next, true));
                }
            }
        })
        .error({
            let shared = Arc::clone(shared);
            let lost = Rc::clone(&lost);
            move |id, _seq, res, _message| {
                if super::connection_lost(id, res) {
                    // Before `failed`, so whoever sees the failure finds the change too.
                    shared.note_outputs();
                    shared.failed.store(true, Ordering::Release);
                    lost.set(true);
                }
            }
        })
        .register();

    Ok(Session {
        _core_listener: core_listener,
        _registry_listener: registry_listener,
        bound,
        devices,
        _clients: clients,
        defaults,
        asked,
        _own_sink: own_sink(&core),
        registry,
        core,
        lost,
    })
}

/// A device the thread follows for its active routes: its proxy and its
/// listener.
struct Routes {
    proxy: DeviceProxy,
    _listener: DeviceListener,
}

/// The device and card profile device node `node` plays through.
fn card_device(node: &graph::Node) -> Option<(u32, i32)> {
    Some((
        node.prop("device.id")?.parse().ok()?,
        node.prop("card.profile.device")?.parse().ok()?,
    ))
}

/// The route index and card profile device of a `Route` param.
fn read_route(param: &Pod) -> Option<(i32, i32)> {
    let (_, Value::Object(object)) =
        PodDeserializer::deserialize_any_from(param.as_bytes()).ok()?
    else {
        return None;
    };
    let mut index = None;
    let mut device = None;
    for property in object.properties {
        match (property.key, property.value) {
            (spa::sys::SPA_PARAM_ROUTE_index, Value::Int(value)) => index = Some(value),
            (spa::sys::SPA_PARAM_ROUTE_device, Value::Int(value)) => device = Some(value),
            _ => {}
        }
    }
    Some((index?, device?))
}

/// Binds a device to learn its active routes, where the session manager
/// keeps a device output's volume.
fn follow_routes(
    registry: &pw::registry::RegistryRc,
    global: &pw::registry::GlobalObject<&DictRef>,
    shared: &Arc<Shared>,
) -> Option<Routes> {
    let proxy: DeviceProxy = registry.bind(global).ok()?;
    let id = global.id;
    let listener = proxy
        .add_listener_local()
        .param({
            let shared = Arc::clone(shared);
            move |_seq, kind, _index, _next, param| {
                if kind != ParamType::Route {
                    return;
                }
                if let Some((index, device)) = param.and_then(read_route) {
                    let before = locked(&shared.routes).insert((id, device), index);
                    if before.is_some_and(|before| before != index)
                        && let Some(notify) = ON_CHANGE.get()
                    {
                        notify();
                    }
                }
            }
        })
        .register();
    proxy.subscribe_params(&[ParamType::Route]);
    Some(Routes {
        proxy,
        _listener: listener,
    })
}

/// A `Route` param that sets `property` on route `index` of card profile
/// device `device`, saved by the session manager.
fn route_param(index: i32, device: i32, property: Property) -> Option<Vec<u8>> {
    let props = Value::Object(Object {
        type_: SpaTypes::ObjectParamProps.as_raw(),
        id: ParamType::Route.as_raw(),
        properties: vec![property],
    });
    let object = Value::Object(Object {
        type_: SpaTypes::ObjectParamRoute.as_raw(),
        id: ParamType::Route.as_raw(),
        properties: vec![
            Property::new(spa::sys::SPA_PARAM_ROUTE_index, Value::Int(index)),
            Property::new(spa::sys::SPA_PARAM_ROUTE_device, Value::Int(device)),
            Property::new(spa::sys::SPA_PARAM_ROUTE_props, props),
            Property::new(spa::sys::SPA_PARAM_ROUTE_save, Value::Bool(true)),
        ],
    });
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &object)
        .ok()
        .map(|(cursor, _)| cursor.into_inner())
}

/// Writes `change` to the output named `name`: on its device's active
/// route when it has one, where the session manager keeps device volumes,
/// else on its node's `Props`.
fn set_volume(
    shared: &Shared,
    bound: &HashMap<u32, Bound>,
    devices: &HashMap<u32, Routes>,
    name: &str,
    change: &Change,
) -> Result<(), BackendError> {
    let (id, route) = {
        let graph = locked(&shared.graph);
        let (id, node) = graph.named(name).ok_or(BackendError::DeviceGone)?;
        let route = card_device(node).and_then(|(device, profile)| {
            let index = *locked(&shared.routes).get(&(device, profile))?;
            Some((device, index, profile))
        });
        (id, route)
    };
    let node = bound.get(&id).ok_or(BackendError::DeviceGone)?;
    let property = match *change {
        Change::Mute(muted) => Property::new(spa::sys::SPA_PROP_mute, Value::Bool(muted)),
        Change::Level(level) => Property::new(
            spa::sys::SPA_PROP_channelVolumes,
            Value::ValueArray(ValueArray::Float(
                node.balance.borrow_mut().write(level, Instant::now()),
            )),
        ),
    };
    if let Some((device, index, profile)) = route
        && let Some(routes) = devices.get(&device)
    {
        let bytes = route_param(index, profile, property).ok_or(BackendError::UnsupportedFormat)?;
        let pod = Pod::from_bytes(&bytes).ok_or(BackendError::UnsupportedFormat)?;
        routes.proxy.set_param(ParamType::Route, 0, pod);
        return Ok(());
    }
    let bytes = props_param(property).ok_or(BackendError::UnsupportedFormat)?;
    let pod = Pod::from_bytes(&bytes).ok_or(BackendError::UnsupportedFormat)?;
    node.proxy.set_param(ParamType::Props, 0, pod);
    Ok(())
}

/// Binds the node of `global` to follow its state, and for an output its
/// format and its own volume.
fn bind_node(
    registry: &pw::registry::RegistryRc,
    global: &pw::registry::GlobalObject<&DictRef>,
    shared: &Arc<Shared>,
    output: bool,
) -> Option<Bound> {
    let proxy: NodeProxy = registry.bind(global).ok()?;
    let id = global.id;
    let balance = Rc::new(RefCell::new(graph::Balance::default()));
    let listener = proxy
        .add_listener_local()
        .info({
            let shared = Arc::clone(shared);
            move |info| {
                let running = matches!(info.state(), NodeState::Running);
                let mut graph = locked(&shared.graph);
                if let Some(node) = graph.nodes.get_mut(&id)
                    && node.running != running
                {
                    node.running = running;
                    note_recording(&shared, &mut graph);
                }
                // An info event without the PROPS flag carries no properties.
                if output
                    && info.change_mask().contains(NodeChangeMask::PROPS)
                    && let Some(props) = info.props()
                    && graph.described(id, owned(props))
                {
                    shared.note_outputs();
                }
            }
        })
        .param({
            let shared = Arc::clone(shared);
            let balance = Rc::clone(&balance);
            move |_seq, kind, _index, _next, param| {
                let Some(param) = param else { return };
                let mut graph = locked(&shared.graph);
                let Some(node) = graph.nodes.get_mut(&id) else {
                    return;
                };
                match kind {
                    ParamType::Format => {
                        let mut info = AudioInfoRaw::new();
                        if info.parse(param).is_ok() && info.rate() > 0 {
                            let count = u16::try_from(info.channels()).unwrap_or(2);
                            node.format = Some((info.rate(), count));
                        }
                    }
                    ParamType::Props => {
                        let Some((mute, volumes)) = read_props(param) else {
                            return;
                        };
                        let previous = node.volume;
                        let previous_loudest = node.loudest;
                        let mut muted = previous.is_some_and(|volume| volume.muted);
                        if let Some(mute) = mute {
                            muted = mute;
                        }
                        let volume = match volumes {
                            Some(volumes) if !volumes.is_empty() => {
                                balance.borrow_mut().seen(&volumes, Instant::now());
                                node.loudest = graph::loudest(&volumes);
                                graph::endpoint_volume(muted, &volumes)
                            }
                            _ => EndpointVolume {
                                muted,
                                level: previous.map_or(1.0, |volume| volume.level),
                                hands_free: false,
                            },
                        };
                        node.volume = Some(volume);
                        if previous != Some(volume) || previous_loudest != node.loudest {
                            let name = node.name().to_owned();
                            drop(graph);
                            if locked(&shared.watched).contains(&name) {
                                locked(&shared.volume_changes).insert(name);
                                if let Some(notify) = ON_CHANGE.get() {
                                    notify();
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        })
        .register();
    if output {
        proxy.subscribe_params(&[ParamType::Props, ParamType::Format]);
    }
    Some(Bound {
        proxy,
        _listener: listener,
        balance,
    })
}

/// AudioSync's own null sink (S477): low in priority, so the session
/// manager never makes it the default by itself, and gone with the
/// connection that made it. It asks for the capture's quantum, since on
/// PipeWire 1.0.5 a player can go silent or crash after the capture changes
/// the one it has there. It locks the quantum while it runs: a call's
/// stream that S487 moves out took the quantum down with it, and the rise
/// after cost every speaker 10 to 20 ms of music.
fn own_sink(core: &pw::core::CoreRc) -> Option<NodeProxy> {
    #[cfg(test)]
    if NO_OWN_SINK.load(Ordering::Acquire) {
        return None;
    }
    let properties = pw::properties::properties! {
        "factory.name" => "support.null-audio-sink",
        "node.name" => OWN_SINK,
        "node.description" => "AudioSync",
        "media.class" => SINK_CLASS,
        "audio.position" => "FL,FR",
        "priority.session" => "0",
        "priority.driver" => "0",
        "node.latency" => super::stream::NODE_LATENCY,
        "node.lock-quantum" => "true",
        "object.linger" => "false",
    };
    core.create_object::<NodeProxy>("adapter", &properties).ok()
}

/// Makes `sink` the configured default sink through the bound `default`
/// metadata, or with `None` clears it.
fn set_default(
    defaults: &Slot<(Metadata, MetadataListener)>,
    sink: Option<&str>,
) -> Result<(), BackendError> {
    let Some((_, (metadata, _))) = &defaults.held else {
        return Err(BackendError::NotResponding);
    };
    let value = sink.map(|sink| serde_json::json!({ "name": sink }).to_string());
    metadata.set_property(
        pw::core::PW_ID_CORE,
        "default.configured.audio.sink",
        value.as_ref().map(|_| "Spa:String:JSON"),
        value.as_deref(),
    );
    Ok(())
}

/// Points stream `node` at `sink` through the bound `default` metadata, or
/// with `None` lets it follow the default sink again (S487).
fn set_target(defaults: &Slot<(Metadata, MetadataListener)>, node: u32, sink: Option<&str>) {
    if let Some((_, (metadata, _))) = &defaults.held {
        metadata.set_property(node, "target.object", None, sink);
    }
}

/// Binds the `default` metadata again, which has PipeWire send all it holds.
fn ask_defaults(held: &Session, shared: &Arc<Shared>, reply: mpsc::Sender<bool>) {
    let mut defaults = held.defaults.borrow_mut();
    let Some(id) = defaults.held.as_ref().map(|(id, _)| *id) else {
        return;
    };
    let global = pw::registry::GlobalObject {
        id,
        permissions: PermissionFlags::empty(),
        type_: ObjectType::Metadata,
        version: 0,
        props: None,
    };
    #[cfg(test)]
    let early = ENDS_FIRST
        .load(Ordering::Acquire)
        .then(|| held.core.sync(0).unwrap());
    let seen = Rc::default();
    let Some(followed) = follow_defaults(&held.registry, &global, shared, Rc::clone(&seen)) else {
        return;
    };
    let Ok(seq) = held.core.sync(0) else {
        return;
    };
    #[cfg(test)]
    let seq = early.unwrap_or(seq);
    #[cfg(test)]
    ASKS.fetch_add(1, Ordering::AcqRel);
    defaults.hold(id, followed);
    *held.asked.borrow_mut() = Some(Asked { seq, seen, reply });
}

/// How often the defaults were read afresh.
#[cfg(test)]
pub(super) static ASKS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Has the end of a fresh read come before what it tells, while it is set.
#[cfg(test)]
pub(super) static ENDS_FIRST: AtomicBool = AtomicBool::new(false);

/// Has the next notice that the own sink became the default get lost.
#[cfg(test)]
pub(super) static LOSES_THE_NOTICE: AtomicBool = AtomicBool::new(false);

/// Has the next notice that another sink than the own one is configured, or
/// none any more, get lost.
#[cfg(test)]
pub(super) static LOSES_THE_CHOICE: AtomicBool = AtomicBool::new(false);

/// Has the next notice that the own sink is configured get lost.
#[cfg(test)]
pub(super) static LOSES_THE_MOVE: AtomicBool = AtomicBool::new(false);

/// Has the next notice that another sink than the own one became the default
/// get lost.
#[cfg(test)]
pub(super) static LOSES_THE_RETURN: AtomicBool = AtomicBool::new(false);

/// Has the next notice that there is no default sink any more get lost.
#[cfg(test)]
pub(super) static LOSES_THE_REMOVAL: AtomicBool = AtomicBool::new(false);

/// Has new connections make no own sink while it is set.
#[cfg(test)]
pub(super) static NO_OWN_SINK: AtomicBool = AtomicBool::new(false);

/// Has the next binding of the `default` metadata fail.
#[cfg(test)]
pub(super) static FAILS_TO_BIND: AtomicBool = AtomicBool::new(false);

/// How often the default sink was told.
#[cfg(test)]
pub(super) static TOLD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Binds the `default` metadata and keeps the default output and input in
/// the graph. PipeWire can withhold a change from the clients already bound
/// while another client is binding, and never send it to them again.
fn follow_defaults(
    registry: &pw::registry::RegistryRc,
    global: &pw::registry::GlobalObject<&DictRef>,
    shared: &Arc<Shared>,
    seen: Rc<Cell<bool>>,
) -> Option<(Metadata, MetadataListener)> {
    #[cfg(test)]
    if FAILS_TO_BIND.swap(false, Ordering::AcqRel) {
        return None;
    }
    let metadata: Metadata = registry.bind(global).ok()?;
    let shared = Arc::clone(shared);
    let listener = metadata
        .add_listener_local()
        .property(move |subject, key, _type, value| {
            if subject != pw::core::PW_ID_CORE {
                return 0;
            }
            let name = value.and_then(default_name);
            #[cfg(test)]
            if key == Some("default.audio.sink")
                && name.as_deref() == Some(OWN_SINK)
                && LOSES_THE_NOTICE.swap(false, Ordering::AcqRel)
            {
                return 0;
            }
            #[cfg(test)]
            if key == Some("default.audio.sink")
                && name.is_none()
                && LOSES_THE_REMOVAL.swap(false, Ordering::AcqRel)
            {
                return 0;
            }
            #[cfg(test)]
            if key == Some("default.configured.audio.sink")
                && name.as_deref() != Some(OWN_SINK)
                && LOSES_THE_CHOICE.swap(false, Ordering::AcqRel)
            {
                return 0;
            }
            #[cfg(test)]
            if key == Some("default.configured.audio.sink")
                && name.as_deref() == Some(OWN_SINK)
                && LOSES_THE_MOVE.swap(false, Ordering::AcqRel)
            {
                return 0;
            }
            #[cfg(test)]
            if key == Some("default.audio.sink")
                && name.as_deref().is_some_and(|name| name != OWN_SINK)
                && LOSES_THE_RETURN.swap(false, Ordering::AcqRel)
            {
                return 0;
            }
            #[cfg(test)]
            if key == Some("default.audio.sink") {
                TOLD.fetch_add(1, Ordering::AcqRel);
            }
            let mut graph = locked(&shared.graph);
            let sinks = |graph: &Graph| {
                let configured = locked(&shared.configured_sink).clone();
                (graph.default_sink.clone(), configured)
            };
            let before = sinks(&graph);
            match key {
                Some("default.audio.sink") => {
                    if graph.default_sink != name {
                        graph.default_sink = name;
                        shared.note_outputs();
                        seen.set(true);
                    }
                }
                Some("default.audio.source") => graph.default_source = name,
                Some("default.configured.audio.sink") => *locked(&shared.configured_sink) = name,
                // Every key cleared at once.
                None => {
                    graph.default_sink = None;
                    *locked(&shared.configured_sink) = None;
                    graph.default_source = None;
                    shared.note_outputs();
                }
                _ => {}
            }
            // A fresh read tells what is held again, before or after its end.
            if sinks(&graph) != before {
                *locked(&shared.mismatch) = Mismatch::Unseen;
            }
            0
        })
        .register();
    Some((metadata, listener))
}

#[cfg(test)]
mod tests {
    use super::Slot;

    #[test]
    fn a_slot_lets_go_only_of_its_own_global_and_then_takes_the_next() {
        let mut defaults = Slot::default();
        assert!(defaults.is_free());
        defaults.hold(40, "metadata of the first session manager");
        assert!(!defaults.is_free());
        assert!(!defaults.removed(41));
        assert!(!defaults.is_free());
        assert!(defaults.removed(40));
        assert!(defaults.is_free());
        defaults.hold(52, "metadata of the restarted one");
        assert!(!defaults.removed(40));
        assert!(defaults.removed(52));
    }
}
