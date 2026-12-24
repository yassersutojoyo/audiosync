//! The part of the PipeWire graph AudioSync reads: outputs (sinks), inputs
//! (sources), the apps' playback streams, their ports and links, and the
//! clients that own them. The registry threads keep a [`Graph`] up to date;
//! everything decided from it (the listing, which app owns a stream, which
//! links a capture needs) is a plain function of it, so it is tested
//! without a daemon.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use audiosync_core::policy::system_volume::{LATE_WRITE, Level, position_db};

use crate::audio::backend::{BackendError, OutputKind};
use crate::audio::controller::LISTENS_ONLY_AFTER;
use crate::audio::outputs::{
    DeviceTraits, Endpoint, EndpointProperties, EndpointReading, Listing, ListingNote, form_factor,
    names_headphones,
};
use crate::audio::process::ProcessTable;
use crate::audio::routing::{EndpointAudio, EndpointVolume};

pub const SINK_CLASS: &str = "Audio/Sink";
/// The node name of AudioSync's own null sink (S477).
pub const OWN_SINK: &str = "audiosync-silent";
pub const STREAM_CLASS: &str = "Stream/Output/Audio";
const INPUT_STREAM_CLASS: &str = "Stream/Input/Audio";
const SOURCE_CLASSES: [&str; 2] = ["Audio/Source", "Audio/Source/Virtual"];

/// Whether a node of `class` is followed for whether it runs.
pub fn follows_state(class: &str) -> bool {
    [SINK_CLASS, STREAM_CLASS, INPUT_STREAM_CLASS].contains(&class)
}

/// The factories of Bluetooth hands-free nodes, for calls only: opening one
/// switches the headset out of its stereo profile.
const HANDS_FREE_FACTORIES: [&str; 2] = ["api.bluez5.sco.sink", "api.bluez5.sco.source"];

/// The executables whose client PID stands for another process: the daemon
/// itself, and its PulseAudio server, which every PulseAudio-API app talks
/// through.
const DAEMON_EXECUTABLES: [&str; 2] = ["pipewire", "pipewire-pulse"];

/// What kind of global an object is, as far as the graph keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Node,
    Port,
    Link,
    Client,
}

/// A node and what was learned about it beyond its global properties.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub props: BTreeMap<String, String>,
    /// Whether its last info said it runs.
    pub running: bool,
    /// An output's own mute and volume, once its `Props` param came.
    pub volume: Option<EndpointVolume>,
    /// Its loudest channel volume, which is above 1 past 100 %.
    pub loudest: f32,
    /// The rate and channels its `Format` param last said.
    pub format: Option<(u32, u16)>,
    /// Whether `props` are its info's, which hold `node.link-group`; the
    /// registry's copy doesn't.
    pub described: bool,
}

impl Node {
    pub fn prop(&self, key: &str) -> Option<&str> {
        self.props.get(key).map(String::as_str)
    }

    pub fn class(&self) -> &str {
        self.prop("media.class").unwrap_or_default()
    }

    pub fn name(&self) -> &str {
        self.prop("node.name").unwrap_or_default()
    }

    /// The name people see: its description, else its nickname, else its
    /// node name.
    pub fn display_name(&self) -> &str {
        ["node.description", "node.nick", "node.name"]
            .into_iter()
            .filter_map(|key| self.prop(key))
            .find(|name| !name.trim().is_empty())
            .unwrap_or_default()
    }

    fn hands_free(&self) -> bool {
        self.prop("factory.name")
            .is_some_and(|factory| HANDS_FREE_FACTORIES.contains(&factory))
    }

    /// An AirPlay speaker PipeWire's own RAOP module publishes.
    fn raop(&self) -> bool {
        self.name().starts_with("raop_sink")
            || self.props.keys().any(|key| key.starts_with("raop."))
    }

    /// Whether it is a software node with no device behind it.
    pub fn virtual_device(&self) -> bool {
        self.prop("device.id").is_none()
    }

    pub fn bluetooth(&self) -> bool {
        self.prop("device.api") == Some("bluez5")
    }

    /// The channel count its properties give, for a node without a format.
    pub fn prop_channels(&self) -> Option<u16> {
        if let Some(channels) = self.prop("audio.channels").and_then(|c| c.parse().ok()) {
            return Some(channels);
        }
        let positions = positions(self.prop("audio.position")?);
        u16::try_from(positions.len()).ok().filter(|&n| n > 0)
    }
}

/// The channel names in an `audio.position` value, `[ FL FR ]` or `FL,FR`.
pub fn positions(value: &str) -> Vec<&str> {
    value
        .split(|c: char| c == ',' || c == '[' || c == ']' || c.is_whitespace())
        .filter(|name| !name.is_empty())
        .collect()
}

/// What calibration needs of a sink, in the Windows terms [`DeviceTraits`]
/// holds: a worn form factor as its Windows value, and a sink [`sink_kind`]
/// calls virtual under the `ROOT` enumerator Windows gives virtual devices.
pub fn sink_traits(node: &Node) -> DeviceTraits {
    let form_factor = match node.prop("device.form-factor") {
        Some("headphone") => Some(form_factor::HEADPHONES),
        Some("headset") => Some(form_factor::HEADSET),
        Some("handset") => Some(form_factor::HANDSET),
        _ if names_headphones(node.name()) => Some(form_factor::HEADPHONES),
        _ => None,
    };
    let kind = sink_kind(node);
    let enumerator = if kind == OutputKind::Virtual {
        Some("ROOT")
    } else {
        node.prop("device.api")
    };
    DeviceTraits {
        form_factor,
        enumerator: enumerator.map(str::to_owned),
        vb_cable: false,
        own_by_name: kind == OutputKind::BuiltIn,
    }
}

/// Whether node name `name`, in lower case, is an analog output of a sound
/// card on the PCI bus: PipeWire keeps the form factor on the card, never on
/// its sinks. A USB device may be named by its port, which starts with the PCI
/// address of its controller. In the Pro Audio profile only device 0 counts,
/// since a display may be any other under a name of its own.
fn onboard(name: &str) -> bool {
    name.starts_with("alsa_output.pci-")
        && !name.contains("-usb-")
        && !name.contains("iec958")
        && (!name.contains(".pro-output-") || name.contains(".pro-output-0"))
}

/// The kind of an output, from its node's properties.
pub fn sink_kind(node: &Node) -> OutputKind {
    let form = node.prop("device.form-factor").unwrap_or_default();
    let worn = matches!(form, "headphone" | "headset");
    if node.bluetooth() {
        return OutputKind::Bluetooth;
    }
    if node.prop("device.bus") == Some("usb") {
        return match form {
            _ if worn => OutputKind::UsbHeadphones,
            "speaker" => OutputKind::UsbSpeakers,
            _ => OutputKind::Usb,
        };
    }
    if worn {
        return OutputKind::Headphones;
    }
    if node.virtual_device() {
        return OutputKind::Virtual;
    }
    let name = node.name().to_ascii_lowercase();
    if name.contains("hdmi") || node.prop("alsa.id").is_some_and(|id| id.contains("HDMI")) {
        return OutputKind::Hdmi;
    }
    if name.contains("displayport") {
        return OutputKind::DisplayPort;
    }
    // A display's sink may say what it is only in its info, which follows it.
    if node.described && (matches!(form, "internal" | "speaker") || onboard(&name)) {
        return OutputKind::BuiltIn;
    }
    OutputKind::Other
}

/// A port of a node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Port {
    pub node: u32,
    pub output: bool,
    pub monitor: bool,
    pub channel: String,
}

/// A link from an output port to an input port.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Link {
    pub output_node: u32,
    pub output_port: u32,
    pub input_node: u32,
    pub input_port: u32,
}

/// A client's process IDs: the one the daemon saw on its socket, and the
/// one the client says it runs as.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Client {
    pub sec_pid: Option<u32>,
    pub app_pid: Option<u32>,
}

/// The graph as the registry announced it.
#[derive(Clone, Debug, Default)]
pub struct Graph {
    pub nodes: BTreeMap<u32, Node>,
    pub ports: BTreeMap<u32, Port>,
    pub links: BTreeMap<u32, Link>,
    pub clients: BTreeMap<u32, Client>,
    /// The node name `default.audio.sink` holds.
    pub default_sink: Option<String>,
    /// The node name `default.audio.source` holds.
    pub default_source: Option<String>,
    /// The capture streams recording a source, and the playback streams beside
    /// them, at the last [`Graph::take_new_recording`].
    recording: BTreeSet<u32>,
    /// The `target.object` each node has in the `default` metadata.
    targets: BTreeMap<u32, String>,
    /// The node name of each Bluetooth device's stereo sink seen in this
    /// run, by `device.id`: its hands-free sink stands in for it (S512).
    pub stereo_sinks: BTreeMap<String, String>,
}

fn number(props: &BTreeMap<String, String>, key: &str) -> Option<u32> {
    props.get(key)?.parse().ok()
}

impl Graph {
    /// Records a global; true when it is an output or input, whose listing
    /// may have changed.
    pub fn add(&mut self, id: u32, kind: Kind, props: BTreeMap<String, String>) -> bool {
        match kind {
            Kind::Node => {
                let class = props.get("media.class").cloned().unwrap_or_default();
                let node = self.nodes.entry(id).or_default();
                node.props = props;
                class == SINK_CLASS || SOURCE_CLASSES.contains(&class.as_str())
            }
            Kind::Port => {
                if let Some(node) = number(&props, "node.id") {
                    self.ports.insert(
                        id,
                        Port {
                            node,
                            output: props.get("port.direction").map(String::as_str) == Some("out"),
                            monitor: props.get("port.monitor").map(String::as_str) == Some("true"),
                            channel: props.get("audio.channel").cloned().unwrap_or_default(),
                        },
                    );
                }
                false
            }
            Kind::Link => {
                let ends = (
                    number(&props, "link.output.node"),
                    number(&props, "link.output.port"),
                    number(&props, "link.input.node"),
                    number(&props, "link.input.port"),
                );
                if let (Some(output_node), Some(output_port), Some(input_node), Some(input_port)) =
                    ends
                {
                    self.links.insert(
                        id,
                        Link {
                            output_node,
                            output_port,
                            input_node,
                            input_port,
                        },
                    );
                }
                false
            }
            Kind::Client => {
                self.clients.insert(
                    id,
                    Client {
                        sec_pid: number(&props, "pipewire.sec.pid"),
                        app_pid: number(&props, "application.process.id"),
                    },
                );
                false
            }
        }
    }

    /// Forgets a global; true when it was an output or input.
    pub fn remove(&mut self, id: u32) -> bool {
        // PipeWire gives a freed ID to the next stream, which wakes the check anew.
        self.recording.remove(&id);
        self.targets.remove(&id);
        self.ports.remove(&id);
        self.links.remove(&id);
        self.clients.remove(&id);
        // PipeWire gives a gone device's ID to another (S512).
        self.stereo_sinks.remove(&id.to_string());
        self.nodes.remove(&id).is_some_and(|node| {
            node.class() == SINK_CLASS || SOURCE_CLASSES.contains(&node.class())
        })
    }

    /// Records the `target.object` node `id` has in the `default` metadata.
    pub fn set_target(&mut self, id: u32, target: Option<&str>) {
        match target {
            Some(target) => self.targets.insert(id, target.to_owned()),
            None => self.targets.remove(&id),
        };
    }

    pub fn sinks(&self) -> impl Iterator<Item = (u32, &Node)> {
        self.nodes
            .iter()
            .filter(|(_, node)| node.class() == SINK_CLASS)
            .map(|(&id, node)| (id, node))
    }

    /// The node named `name`, of any class, else the hands-free sink
    /// standing in for the stereo sink of that name (S512).
    pub fn named(&self, name: &str) -> Option<(u32, &Node)> {
        self.nodes
            .iter()
            .find(|(_, node)| node.name() == name)
            .map(|(&id, node)| (id, node))
            .or_else(|| {
                self.sinks()
                    .find(|(_, node)| self.stand_in_for(node) == Some(name))
            })
    }

    /// The node name a call's `target.object` takes for output `name`: the
    /// hands-free sink's own while it stands in for `name` (S511, S512).
    pub fn target_name<'a>(&'a self, name: &'a str) -> &'a str {
        self.named(name).map_or(name, |(_, node)| node.name())
    }

    /// The name sink `name` is listed under: a headset's in call mode is
    /// its stereo sink's (S512).
    pub fn listed_name(&self, name: String) -> String {
        self.sinks()
            .find(|(_, node)| node.name() == name)
            .and_then(|(_, node)| self.stand_in_for(node))
            .map(str::to_owned)
            .unwrap_or(name)
    }

    /// Output `name`'s own volume.
    pub fn volume(&self, name: &str) -> Result<EndpointVolume, BackendError> {
        let (_, node) = self.named(name).ok_or(BackendError::DeviceGone)?;
        let volume = node.volume.ok_or(BackendError::NotResponding)?;
        Ok(EndpointVolume {
            hands_free: node.hands_free(),
            ..volume
        })
    }

    /// The stereo sink's node name that hands-free sink `node` is listed
    /// under while no stereo sink of that name is present (S512).
    fn stand_in_for(&self, node: &Node) -> Option<&str> {
        if !node.hands_free() {
            return None;
        }
        let name = self.stereo_sinks.get(node.prop("device.id")?)?;
        let present = self
            .sinks()
            .any(|(_, sink)| sink.name() == name && !sink.hands_free());
        (!present).then_some(name.as_str())
    }

    /// The input node named `name`, to capture as the source.
    pub fn capture_input(&self, name: &str) -> Result<&Node, BackendError> {
        let (_, node) = self.named(name).ok_or(BackendError::InputGone)?;
        // The listing leaves a hands-free node out, so one saved anyway counts as not connected.
        (!node.hands_free())
            .then_some(node)
            .ok_or(BackendError::InputGone)
    }

    /// The rate and channels to play to output `id` at: its own format,
    /// else what its properties say, else 48 kHz stereo; at most its first
    /// [`MAX_CHANNELS`](super::format::MAX_CHANNELS) channels.
    pub fn sink_format(&self, id: u32) -> (u32, u16) {
        let Some(node) = self.nodes.get(&id) else {
            return (48_000, 2);
        };
        let (rate, channels) = node.format.unwrap_or_else(|| {
            let rate = node.prop("audio.rate").and_then(|rate| rate.parse().ok());
            (rate.unwrap_or(48_000), node.prop_channels().unwrap_or(2))
        });
        (rate, channels.min(super::format::MAX_CHANNELS))
    }

    /// The default input device, when one is set and present.
    pub fn default_input(&self) -> Option<(u32, &Node)> {
        self.named(self.default_source.as_deref()?)
            .filter(|(_, node)| SOURCE_CLASSES.contains(&node.class()))
    }

    /// Whether the default input is a Bluetooth hands-free one.
    pub fn default_input_hands_free(&self) -> bool {
        self.default_input()
            .is_some_and(|(_, node)| node.hands_free())
    }

    /// The outputs to list, by node name: every sink but a Bluetooth
    /// hands-free one, PipeWire's own AirPlay sinks, which AudioSync
    /// reaches through its own sender, and AudioSync's own sink (S477).
    pub fn listing(&self) -> Listing {
        let mut listing = Listing::default();
        for (_, node) in self.sinks() {
            let mut id = node.name().to_owned();
            if id.is_empty() || id == OWN_SINK {
                continue;
            }
            let name = Some(node.display_name().to_owned()).filter(|name| !name.is_empty());
            if node.hands_free() {
                let Some(stereo) = self.stand_in_for(node) else {
                    listing.notes.push(ListingNote::HandsFree { id, name });
                    continue;
                };
                id = stereo.to_owned();
            }
            if node.raop() {
                listing.notes.push(ListingNote::NetworkSpeaker { id, name });
                continue;
            }
            listing.endpoints.push(Endpoint {
                // A stand-in is the default under its own name too (S512).
                is_default: self
                    .default_sink
                    .as_deref()
                    .is_some_and(|default| default == id || default == node.name()),
                name_read: name.is_some(),
                name: name.unwrap_or_else(|| id.clone()),
                kind: sink_kind(node),
                traits: sink_traits(node),
                id,
            });
        }
        listing.endpoints.sort_by(|a, b| a.id.cmp(&b.id));
        listing
    }

    /// The input devices, hands-free ones left out.
    pub fn inputs(&self) -> Vec<EndpointReading> {
        self.nodes
            .values()
            .filter(|node| SOURCE_CLASSES.contains(&node.class()) && !node.hands_free())
            .filter(|node| !node.name().is_empty())
            .enumerate()
            .map(|(index, node)| EndpointReading {
                index: u32::try_from(index).unwrap_or(u32::MAX),
                id: Ok(node.name().to_owned()),
                properties: Ok(EndpointProperties {
                    name: Some(node.display_name().to_owned()),
                    form_factor: None,
                    enumerator: node.prop("device.api").map(str::to_owned),
                    display_port: false,
                    channels: node
                        .prop_channels()
                        .map(|channels| channels.min(super::format::MAX_CHANNELS)),
                    vb_cable: false,
                }),
            })
            .collect()
    }

    /// The process that owns node `id`: its client's socket PID, unless
    /// that is the daemon or its PulseAudio server, which speak for the app
    /// that says which process it is. A PID that doesn't run is no app.
    pub fn owner_pid(&self, id: u32, processes: &ProcessTable) -> Option<u32> {
        let node = self.nodes.get(&id)?;
        let client = self.clients.get(&number(&node.props, "client.id")?)?;
        let sec_pid = client.sec_pid?;
        let entry = processes.get(sec_pid)?;
        if DAEMON_EXECUTABLES.contains(&entry.executable.as_str()) {
            return client.app_pid.filter(|&pid| processes.contains(pid));
        }
        Some(sec_pid)
    }

    /// The apps' playback streams.
    pub fn streams(&self) -> impl Iterator<Item = u32> + '_ {
        self.nodes
            .iter()
            .filter(|(_, node)| node.class() == STREAM_CLASS)
            .map(|(&id, _)| id)
    }

    /// Whether a capture stream started recording a source since the last
    /// call, or a playback stream came while one records, so a call is left
    /// out at once rather than at the next poll (S514).
    pub fn take_new_recording(&mut self) -> bool {
        let sources: BTreeSet<u32> = self
            .nodes
            .iter()
            .filter(|(_, node)| SOURCE_CLASSES.contains(&node.class()))
            .map(|(&id, _)| id)
            .collect();
        let mut recording: BTreeSet<u32> = self
            .nodes
            .iter()
            .filter(|(_, node)| node.class() == INPUT_STREAM_CLASS && node.running)
            .map(|(&id, _)| id)
            .filter(|&id| sources.iter().any(|&source| self.linked_into(source, id)))
            .collect();
        if !recording.is_empty() {
            recording.extend(self.streams());
        }
        let new = !recording.is_subset(&self.recording);
        self.recording = recording;
        new
    }

    /// The owners of every running capture stream linked from a source:
    /// the apps listening to a microphone (S487). A noise filter or an
    /// equalizer is none: the daemon runs it, or it owns a sink or a source.
    pub fn listening_pids(&self, processes: &ProcessTable) -> Vec<u32> {
        let sources: BTreeSet<u32> = self
            .nodes
            .iter()
            .filter(|(_, node)| SOURCE_CLASSES.contains(&node.class()))
            .map(|(&id, _)| id)
            .collect();
        let effects: BTreeSet<u32> = self
            .sinks()
            .map(|(id, _)| id)
            .chain(sources.iter().copied())
            .filter_map(|id| self.owner_pid(id, processes))
            .collect();
        let pids: BTreeSet<u32> = self
            .nodes
            .iter()
            .filter(|(_, node)| node.class() == INPUT_STREAM_CLASS && node.running)
            .map(|(&id, _)| id)
            .filter(|&id| sources.iter().any(|&source| self.linked_into(source, id)))
            .filter_map(|id| self.owner_pid(id, processes))
            .filter(|pid| {
                !effects.contains(pid)
                    && processes.get(*pid).is_some_and(|entry| {
                        !DAEMON_EXECUTABLES.contains(&entry.executable.as_str())
                    })
            })
            .collect();
        pids.into_iter().collect()
    }

    /// The playback streams owned by one of `pids`.
    pub fn streams_of(&self, pids: &[u32], processes: &ProcessTable) -> Vec<u32> {
        self.streams()
            .filter(|&id| {
                self.owner_pid(id, processes)
                    .is_some_and(|pid| pids.contains(&pid))
            })
            .collect()
    }

    /// The playback streams of `pids` whose `target.object` must be set to
    /// `sink` or cleared to match, `targeted` holding the sink each was set
    /// to (S487, S511). One in AudioSync's own sink, where nobody hears it,
    /// is set again: the user moved it to a sink that left.
    pub fn to_target(
        &self,
        targeted: &mut BTreeMap<String, String>,
        pids: &[u32],
        processes: &ProcessTable,
        sink: Option<&str>,
    ) -> Vec<u32> {
        // Keyed by `object.serial`: PipeWire gives a freed node ID to the
        // next node, never a serial.
        let serial = |id: &u32| self.nodes.get(id)?.prop("object.serial");
        let live: BTreeSet<&str> = self.streams().filter_map(|id| serial(&id)).collect();
        targeted.retain(|key, _| live.contains(key.as_str()));
        let own = self.named(OWN_SINK).map(|(id, _)| id);
        let unheard = |id: u32| own.is_some_and(|own| self.linked_into(id, own));
        self.streams_of(pids, processes)
            .into_iter()
            .filter(|id| match (serial(id), sink) {
                (Some(key), Some(sink)) => {
                    let was = targeted.insert(key.to_owned(), sink.to_owned());
                    was.as_deref() != Some(sink) || unheard(*id)
                }
                (Some(key), None) => targeted.remove(key).is_some(),
                (None, _) => false,
            })
            .collect()
    }

    /// The sink a call goes to once the recorded default left: the one with
    /// the highest session priority but AudioSync's own, as PipeWire's own
    /// pick of a default ranks them, a hands-free one included (S511).
    pub fn call_sink(&self) -> Option<String> {
        let priority = |node: &Node| {
            node.prop("priority.session")
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(0)
        };
        self.sinks()
            .filter(|(_, node)| node.name() != OWN_SINK)
            .max_by_key(|(id, node)| (priority(node), std::cmp::Reverse(*id)))
            .map(|(_, node)| node.name().to_owned())
    }

    /// Whether stream `id` is linked into node `sink`.
    fn linked_into(&self, id: u32, sink: u32) -> bool {
        self.links
            .values()
            .any(|link| link.output_node == id && link.input_node == sink)
    }

    /// The owners of every stream linked into an output.
    pub fn session_pids(&self, processes: &ProcessTable) -> Vec<u32> {
        let sinks: BTreeSet<u32> = self.sinks().map(|(id, _)| id).collect();
        let pids: BTreeSet<u32> = self
            .streams()
            .filter(|&id| sinks.iter().any(|&sink| self.linked_into(id, sink)))
            .filter_map(|id| self.owner_pid(id, processes))
            .collect();
        pids.into_iter().collect()
    }

    /// Each listed output as the double-audio check reads it.
    pub fn endpoint_audio(&self, processes: &ProcessTable) -> Vec<EndpointAudio> {
        let listing = self.listing();
        listing
            .endpoints
            .iter()
            .filter_map(|endpoint| {
                let (sink, node) = self.named(&endpoint.id)?;
                let pids: BTreeSet<u32> = self
                    .streams()
                    .filter(|&id| self.nodes.get(&id).is_some_and(|stream| stream.running))
                    .filter(|&id| self.linked_into(id, sink))
                    .filter_map(|id| self.owner_pid(id, processes))
                    .collect();
                Some(EndpointAudio {
                    id: endpoint.id.clone(),
                    name: endpoint.name.clone(),
                    is_default: endpoint.is_default,
                    virtual_device: node.virtual_device(),
                    volume: node.volume,
                    active_pids: pids.into_iter().collect(),
                    silent_pids: Vec::new(),
                    mix_pids: Vec::new(),
                })
            })
            .collect()
    }

    /// The links a capture keeps, `takes` saying which streams it records:
    /// for the whole system (`whole_system`) the default output's monitor
    /// while it holds none of AudioSync's streams, and beside it, on ports of
    /// their own, each stream's own links (S521). The whole system never
    /// takes a filter's playback (S479).
    pub fn capture_links(
        &self,
        capture: u32,
        whole_system: bool,
        takes: impl Fn(u32) -> bool,
    ) -> CaptureLinks {
        self.links_taken(capture, whole_system, whole_system, takes)
    }

    /// [`Graph::capture_links`], the default output's monitor taken only
    /// with `monitor`.
    fn links_taken(
        &self,
        capture: u32,
        whole_system: bool,
        monitor: bool,
        takes: impl Fn(u32) -> bool,
    ) -> CaptureLinks {
        // A filter's output side (an equalizer sink's playback) shares a link
        // group with its sink or reads the sink's monitor: it plays audio
        // that arrives once already, a call or AudioSync's own copy with it.
        let sinks: BTreeSet<u32> = self.sinks().map(|(id, _)| id).collect();
        let groups: BTreeSet<&str> = self
            .sinks()
            .filter_map(|(_, node)| node.prop("node.link-group"))
            .collect();
        let filter = |id: u32| {
            self.nodes
                .get(&id)
                .and_then(|node| node.prop("node.link-group"))
                .is_some_and(|group| groups.contains(group))
                || self.links.values().any(|link| {
                    link.input_node == id
                        && sinks.contains(&link.output_node)
                        && self
                            .ports
                            .get(&link.output_port)
                            .is_some_and(|port| port.monitor)
                })
        };
        // Until its info and its sinks' have come, a stream of a client that
        // also made a sink may be one: it waits, about one round trip.
        let waits = |id: u32| {
            whole_system
                && self.nodes.get(&id).is_some_and(|node| {
                    node.prop("client.id").is_some_and(|client| {
                        self.sinks().any(|(_, sink)| {
                            sink.prop("client.id") == Some(client)
                                && !(sink.described && node.described)
                        })
                    })
                })
        };
        let takes = |id: u32| takes(id) && !waits(id) && !(whole_system && filter(id));
        if !whole_system {
            return CaptureLinks {
                links: self.wanted_links(capture, takes),
                front: true,
            };
        }
        let monitor = monitor
            .then(|| self.monitor_links(capture, &takes, &waits))
            .flatten();
        let front = monitor.is_some();
        // Beside the monitor a new player waits for its output: linked here
        // first, it would play its first frames to nobody.
        let plays = |id: u32| !front || sinks.iter().any(|&sink| self.linked_into(id, sink));
        let mut links = self.stream_links(capture, STREAM_PORTS, |id| takes(id) && plays(id));
        links.extend(monitor.unwrap_or_default());
        CaptureLinks { links, front }
    }

    /// Takes info `props` for node `id`: all its properties. Whether they
    /// changed or are its first.
    pub fn described(&mut self, id: u32, props: BTreeMap<String, String>) -> bool {
        let Some(node) = self.nodes.get_mut(&id) else {
            return false;
        };
        let changed = !node.described || node.props != props;
        node.props = props;
        node.described = true;
        // Here and not in `add`: the registry's copy has no `device.api`.
        if node.class() == SINK_CLASS
            && node.bluetooth()
            && !node.hands_free()
            && let Some(device) = node.prop("device.id")
        {
            self.stereo_sinks
                .insert(device.to_owned(), node.name().to_owned());
        }
        changed
    }

    /// The processes of `left_out` whose call may sound any moment, given
    /// when each app was first left out, by executable, `None` once it
    /// played (S487).
    pub fn awaited_calls(
        &self,
        left_out: &[u32],
        listened_since: &mut BTreeMap<String, Option<Instant>>,
        now: Instant,
        processes: &ProcessTable,
    ) -> Vec<u32> {
        let mut awaited = left_out.to_vec();
        awaited.retain(|&pid| {
            processes.get(pid).is_some_and(|app| {
                let since = listened_since.entry(app.executable.clone());
                let since = since.or_insert(Some(now));
                if !self.plays_nowhere(pid, processes) {
                    *since = None;
                }
                since.is_none_or(|since| {
                    now.duration_since(since).as_secs_f64() < LISTENS_ONLY_AFTER
                })
            })
        });
        awaited
    }

    /// [`Graph::capture_links`] without the streams owned by `left_out`: a
    /// call plays on its own output and nowhere else (S485, S487). While one
    /// of them is in the default output or names no other, or an app of
    /// `awaited` plays nowhere yet, only the other streams are linked: that
    /// output's monitor would carry the call.
    pub fn capture_links_leaving_out(
        &self,
        capture: u32,
        whole_system: bool,
        takes: impl Fn(u32) -> bool,
        left_out: &[u32],
        awaited: &[u32],
        processes: &ProcessTable,
    ) -> CaptureLinks {
        let streams = self.streams_of(left_out, processes);
        let silent = |&pid: &u32| self.plays_nowhere(pid, processes);
        let monitor = whole_system
            && streams.iter().all(|&id| self.names_another_output(id))
            && !awaited.iter().any(silent);
        self.links_taken(capture, whole_system, monitor, |id| {
            !streams.contains(&id) && takes(id)
        })
    }

    /// Whether stream `id` names a listed output that is not the default as
    /// its own; the session manager moves any other to each new default.
    fn names_another_output(&self, id: u32) -> bool {
        let named = self
            .nodes
            .get(&id)
            .and_then(|node| node.prop("target.object"));
        let target = self.targets.get(&id).map(String::as_str).or(named);
        target.is_some_and(|target| {
            self.sinks().any(|(_, sink)| {
                let is_it = sink.name() == target || sink.prop("object.serial") == Some(target);
                is_it && self.default_sink.as_deref() != Some(sink.name())
            })
        })
    }

    /// Whether no process of `pid`'s app owns a playback stream.
    fn plays_nowhere(&self, pid: u32, processes: &ProcessTable) -> bool {
        let app = |pid: u32| processes.get(pid).map(|entry| entry.executable.as_str());
        !self.streams().any(|id| {
            self.owner_pid(id, processes)
                .is_some_and(|owner| app(owner) == app(pid))
        })
    }

    /// The default output's monitor into `capture`, while it holds none of
    /// AudioSync's streams: each of those plays into another output, or
    /// names one by `target.object` before it is linked. A taken stream
    /// that plays only into other outputs is linked beside it. A stream in
    /// the default output reaches the capture from its first buffer. A
    /// stream that `waits` changes nothing yet.
    fn monitor_links(
        &self,
        capture: u32,
        takes: &impl Fn(u32) -> bool,
        waits: &impl Fn(u32) -> bool,
    ) -> Option<BTreeSet<Link>> {
        let (default, node) = self.named(self.default_sink.as_deref()?)?;
        let serial = node.prop("object.serial");
        let sinks: BTreeSet<u32> = self.sinks().map(|(id, _)| id).collect();
        let mut links = self.channel_links(default, true, capture, MONITOR_PORTS);
        if links.is_empty() {
            return None;
        }
        for stream in self.streams().filter(|&id| id != capture && !waits(id)) {
            let outputs: BTreeSet<u32> = self
                .links
                .values()
                .filter(|link| link.output_node == stream && sinks.contains(&link.input_node))
                .map(|link| link.input_node)
                .collect();
            if takes(stream) {
                if !outputs.is_empty() && !outputs.contains(&default) {
                    links.extend(self.channel_links(stream, false, capture, MONITOR_PORTS));
                }
                continue;
            }
            let target = self
                .nodes
                .get(&stream)
                .and_then(|node| node.prop("target.object"));
            let elsewhere = if outputs.is_empty() {
                target.is_some() && target != serial
            } else {
                !outputs.contains(&default)
            };
            if !elsewhere {
                return None;
            }
        }
        Some(links)
    }

    /// The links that bring every stream `takes` accepts into `capture`'s
    /// front ports, channel to channel ([`input_channels`]).
    pub fn wanted_links(&self, capture: u32, takes: impl Fn(u32) -> bool) -> BTreeSet<Link> {
        self.stream_links(capture, FRONT_PORTS, takes)
    }

    /// [`Graph::wanted_links`] into the capture's ports `into`, left and right.
    fn stream_links(
        &self,
        capture: u32,
        into: [&str; 2],
        takes: impl Fn(u32) -> bool,
    ) -> BTreeSet<Link> {
        self.streams()
            .filter(|&id| id != capture && takes(id))
            .flat_map(|stream| self.channel_links(stream, false, capture, into))
            .collect()
    }

    /// The links from `source`'s output ports, its monitor ports for
    /// `monitor`, into `capture`'s input ports `into`, left and right,
    /// channel to channel.
    fn channel_links(
        &self,
        source: u32,
        monitor: bool,
        capture: u32,
        into: [&str; 2],
    ) -> BTreeSet<Link> {
        let inputs: Vec<(u32, &Port)> = self
            .ports
            .iter()
            .filter(|(_, port)| port.node == capture && !port.output)
            .map(|(&id, port)| (id, port))
            .collect();
        let mut links = BTreeSet::new();
        let outputs = self
            .ports
            .iter()
            .filter(|(_, port)| port.node == source && port.output && port.monitor == monitor);
        for (&output_port, port) in outputs {
            for channel in input_channels(&port.channel) {
                let named = into[usize::from(*channel == "FR")];
                for &(input_port, _) in inputs.iter().filter(|(_, input)| input.channel == named) {
                    links.insert(Link {
                        output_node: source,
                        output_port,
                        input_node: capture,
                        input_port,
                    });
                }
            }
        }
        links
    }
}

/// The links of a capture.
pub struct CaptureLinks {
    pub links: BTreeSet<Link>,
    /// Whether the first pair of ports holds all it records: the streams of
    /// chosen apps or the default output's monitor. Else only
    /// [`STREAM_PORTS`] do.
    pub front: bool,
}

/// The input ports of a capture of apps, left and right.
const FRONT_PORTS: [&str; 2] = ["FL", "FR"];

/// The whole system's capture has a pair for the default output's monitor
/// and one for the apps' own streams (S521).
const MONITOR_PORTS: [&str; 2] = ["AUX0", "AUX1"];
const STREAM_PORTS: [&str; 2] = ["AUX2", "AUX3"];

/// The capture's stereo channels a stream's channel goes to: front and
/// centre or mono to both, sides and rears to their own side; LFE and the
/// rest are left out.
pub fn input_channels(channel: &str) -> &'static [&'static str] {
    match channel {
        "FL" | "SL" | "RL" => &["FL"],
        "FR" | "SR" | "RR" => &["FR"],
        "MONO" | "FC" => &["FL", "FR"],
        _ => &[],
    }
}

/// Which streams a capture takes, by owner process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Filter {
    /// Every stream except those of this process's tree (AudioSync's own).
    Except(u32),
    /// Only the streams of these processes' trees.
    Trees(Vec<u32>),
}

impl Filter {
    /// Whether a stream owned by `pid` (`None`: unknown) is captured.
    pub fn takes(&self, pid: Option<u32>, processes: &ProcessTable) -> bool {
        match (self, pid) {
            (Filter::Except(own), Some(pid)) => !processes.in_tree(pid, *own),
            (Filter::Except(_), None) => true,
            (Filter::Trees(roots), Some(pid)) => {
                roots.iter().any(|&root| processes.in_tree(pid, root))
            }
            (Filter::Trees(_), None) => false,
        }
    }
}

/// An output's mute and volume from its `Props` param: the loudest channel,
/// on the cubic scale desktop sliders show.
pub fn endpoint_volume(muted: bool, channel_volumes: &[f32]) -> EndpointVolume {
    EndpointVolume {
        muted,
        level: loudest(channel_volumes).cbrt().min(1.0),
        hands_free: false,
    }
}

pub fn loudest(channel_volumes: &[f32]) -> f32 {
    channel_volumes.iter().copied().fold(0.0_f32, f32::max)
}

/// The linear channel volume for a slider `level`.
pub fn linear_volume(level: f32) -> f32 {
    let level = level.clamp(0.0, 1.0);
    level * level * level
}

/// The balance between an output's channels, which every level set keeps.
/// Learned from the user's changes alone: what the device makes of AudioSync's
/// own writes, rounded or late, would let it drift.
#[derive(Debug, Default)]
pub struct Balance {
    /// The last channel volumes that weren't all 0.
    channels: Vec<f32>,
    last: Vec<f32>,
    written: Option<(Instant, Vec<f32>)>,
}

impl Balance {
    /// The output reads `volumes`.
    pub fn seen(&mut self, volumes: &[f32], now: Instant) {
        if self.last == volumes {
            return;
        }
        self.last = volumes.to_vec();
        let ours = self.recent(now).is_some();
        let heard = volumes.iter().any(|volume| *volume > 0.0);
        if self.channels.len() != volumes.len() || (heard && !ours) {
            self.channels = volumes.to_vec();
        }
    }

    /// The last write, while it may still show.
    fn recent(&self, now: Instant) -> Option<&Vec<f32>> {
        let (at, channels) = self.written.as_ref()?;
        (now.duration_since(*at) <= LATE_WRITE).then_some(channels)
    }

    /// The channel volumes to write for the slider `level`: as they are when
    /// they read as it already, also above 100 %.
    pub fn write(&mut self, level: f32, now: Instant) -> Vec<f32> {
        let stands = self.recent(now).unwrap_or(&self.last);
        let same = (endpoint_volume(false, stands).level - level).abs() < 1e-6;
        let channels = if same && !stands.is_empty() {
            stands.clone()
        } else {
            balanced(&self.channels, level)
        };
        self.written = Some((now, channels.clone()));
        channels
    }

    #[cfg(test)]
    pub fn at(&self, level: f32) -> Vec<f32> {
        balanced(&self.channels, level)
    }
}

/// The channel volumes that put the loudest at the slider `level` and keep
/// the ratio of `balance`, the last ones that weren't all 0.
fn balanced(balance: &[f32], level: f32) -> Vec<f32> {
    let linear = linear_volume(level);
    let loudest = loudest(balance);
    if loudest <= 0.0 {
        return vec![linear; balance.len().max(1)];
    }
    balance
        .iter()
        .map(|channel| channel / loudest * linear)
        .collect()
}

/// The slider level a write of `level` reads as.
pub fn reads_back(level: f32) -> f32 {
    endpoint_volume(false, &[linear_volume(level)]).level
}

/// A slider level with its 20 log10 of the channel volume (S499).
pub fn system_level(level: f32) -> Level {
    let position = f64::from(level);
    Level {
        position,
        db: position_db(position * 100.0),
    }
}

/// [`system_level`] of an output whose loudest channel volume is `loudest`:
/// past 100 % the slider stops and the dB go on.
pub fn heard_level(level: f32, loudest: f32) -> Level {
    let mut heard = system_level(level);
    if loudest > 1.0 {
        heard.db = 20.0 * f64::from(loudest).log10();
    }
    heard
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::audio::outputs::{MicKind, reference_output};
    use crate::audio::process::ProcessEntry;

    fn props(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn process(pid: u32, parent_pid: u32, executable: &str) -> ProcessEntry {
        ProcessEntry {
            pid,
            parent_pid,
            created: Some(u64::from(pid)),
            executable: executable.to_owned(),
        }
    }

    fn sink(graph: &mut Graph, id: u32, extra: &[(&str, &str)]) {
        let mut all = props(&[("media.class", SINK_CLASS)]);
        all.extend(props(extra));
        graph.add(id, Kind::Node, all);
    }

    // covers: S381
    #[test]
    fn sinks_are_listed_by_node_name_with_the_default_marked() {
        let mut graph = Graph::default();
        sink(
            &mut graph,
            40,
            &[("node.name", "as-b"), ("node.description", "Second")],
        );
        sink(
            &mut graph,
            41,
            &[("node.name", "as-a"), ("node.nick", "First")],
        );
        graph.default_sink = Some("as-a".to_owned());
        let listing = graph.listing();
        let ids: Vec<&str> = listing.endpoints.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["as-a", "as-b"]);
        assert!(listing.endpoints[0].is_default);
        assert_eq!(listing.endpoints[0].name, "First");
        assert_eq!(listing.endpoints[1].name, "Second");
        assert_eq!(listing.endpoints[1].kind, OutputKind::Virtual);
        assert!(listing.notes.is_empty());
    }

    // covers: S381
    #[test]
    fn hands_free_and_airplay_sinks_are_left_out_with_a_note() {
        let mut graph = Graph::default();
        sink(
            &mut graph,
            1,
            &[
                ("node.name", "bluez_output.sco"),
                ("factory.name", "api.bluez5.sco.sink"),
            ],
        );
        sink(&mut graph, 2, &[("node.name", "raop_sink.kitchen")]);
        sink(
            &mut graph,
            3,
            &[
                ("node.name", "bluez_output.a2dp"),
                ("factory.name", "api.bluez5.a2dp.sink"),
            ],
        );
        let listing = graph.listing();
        assert_eq!(listing.endpoints.len(), 1);
        assert!(matches!(listing.notes[0], ListingNote::HandsFree { .. }));
        assert!(matches!(
            listing.notes[1],
            ListingNote::NetworkSpeaker { .. }
        ));
    }

    // covers: S512
    #[test]
    fn a_headsets_hands_free_profile_keeps_its_output_and_gives_it_back() {
        const STEREO: &str = "bluez_output.00_11_22_33_44_55.1";
        const HANDS_FREE: &str = "bluez_output.00_11_22_33_44_55.0";
        // The registry announces a node without its factory and API, which
        // come in its info a moment later.
        let headset = |graph: &mut Graph, id: u32, name: &str, factory: &str| {
            let serial = (id + 100).to_string();
            sink(
                graph,
                id,
                &[
                    ("node.name", name),
                    ("node.description", "Headset"),
                    ("device.id", "40"),
                    ("object.serial", serial.as_str()),
                ],
            );
            info(
                graph,
                id,
                &[("factory.name", factory), ("device.api", "bluez5")],
            );
        };
        let ids = |graph: &Graph| -> Vec<String> {
            let listing = graph.listing();
            assert!(listing.notes.is_empty(), "{:?}", listing.notes);
            listing
                .endpoints
                .into_iter()
                .map(|output| output.id)
                .collect()
        };
        let processes = ProcessTable::new([process(60, 1, "call")]);
        let mut graph = Graph::default();
        sink(&mut graph, 1, &[("node.name", "alsa_output.speakers")]);
        headset(&mut graph, 2, STEREO, "api.bluez5.a2dp.sink");
        assert_eq!(ids(&graph), ["alsa_output.speakers", STEREO]);

        // A call starts: the stereo sink goes and the hands-free one comes.
        graph.remove(2);
        headset(&mut graph, 3, HANDS_FREE, "api.bluez5.sco.sink");
        assert_eq!(ids(&graph), ["alsa_output.speakers", STEREO]);
        assert_eq!(graph.listing().endpoints[1].kind, OutputKind::Bluetooth);
        assert_eq!(graph.named(STEREO).map(|(id, _)| id), Some(3));
        // PipeWire has no node of the stereo name to send the call to.
        assert_eq!(graph.target_name(STEREO), HANDS_FREE);
        // The default sink is the hands-free one, by its own node name.
        graph.default_sink = Some("bluez_output.00_11_22_33_44_55.0".to_owned());
        assert!(graph.listing().endpoints[1].is_default);
        let default = graph.default_sink.clone().unwrap();
        assert_eq!(graph.listed_name(default), STEREO);
        let speakers = "alsa_output.speakers";
        assert_eq!(graph.listed_name(speakers.to_owned()), speakers);
        graph.nodes.get_mut(&3).unwrap().volume = Some(endpoint_volume(false, &[1.0]));
        assert!(graph.volume(STEREO).unwrap().hands_free);
        // The call plays in the headset, under the headset's row.
        graph.add(170, Kind::Client, props(&[("pipewire.sec.pid", "60")]));
        played_into(&mut graph, 16, 3, &[("client.id", "170")]);
        graph.nodes.get_mut(&16).unwrap().running = true;
        let audio = graph.endpoint_audio(&processes);
        assert_eq!(audio[1].id, STEREO);
        assert_eq!(audio[1].active_pids, [60]);

        // The call ends: the stereo sink is the output again.
        graph.remove(16);
        graph.remove(3);
        headset(&mut graph, 2, STEREO, "api.bluez5.a2dp.sink");
        assert_eq!(ids(&graph), ["alsa_output.speakers", STEREO]);
        assert_eq!(graph.named(STEREO).map(|(id, _)| id), Some(2));
        assert_eq!(graph.target_name(STEREO), STEREO);
        graph.nodes.get_mut(&2).unwrap().volume = Some(endpoint_volume(false, &[1.0]));
        assert!(!graph.volume(STEREO).unwrap().hands_free);

        // It disconnects, and another headset gets its device ID, already
        // in call mode.
        graph.remove(2);
        graph.remove(40);
        headset(&mut graph, 4, "bluez_output.other", "api.bluez5.sco.sink");
        assert!(graph.named(STEREO).is_none());
    }

    #[test]
    fn audiosyncs_own_sink_is_not_an_output() {
        let mut graph = Graph::default();
        sink(&mut graph, 1, &[("node.name", "audiosync-silent")]);
        sink(&mut graph, 2, &[("node.name", "alsa_output.speakers")]);
        graph.default_sink = Some("audiosync-silent".to_owned());
        let ids: Vec<String> = graph
            .listing()
            .endpoints
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(ids, ["alsa_output.speakers"]);
    }

    // covers: S381
    #[test]
    fn kinds_come_from_bus_form_factor_and_name() {
        let node = |pairs: &[(&str, &str)]| Node {
            props: props(pairs),
            described: true,
            ..Node::default()
        };
        let device = ("device.id", "7");
        assert_eq!(
            sink_kind(&node(&[device, ("device.api", "bluez5")])),
            OutputKind::Bluetooth
        );
        assert_eq!(
            sink_kind(&node(&[
                device,
                ("device.bus", "usb"),
                ("device.form-factor", "headset")
            ])),
            OutputKind::UsbHeadphones
        );
        assert_eq!(
            sink_kind(&node(&[device, ("device.bus", "usb")])),
            OutputKind::Usb
        );
        assert_eq!(
            sink_kind(&node(&[device, ("device.form-factor", "headphone")])),
            OutputKind::Headphones
        );
        assert_eq!(
            sink_kind(&node(&[
                device,
                ("node.name", "alsa_output.pci.hdmi-stereo")
            ])),
            OutputKind::Hdmi
        );
        assert_eq!(
            sink_kind(&node(&[device, ("device.form-factor", "internal")])),
            OutputKind::BuiltIn
        );
        assert_eq!(sink_kind(&node(&[device])), OutputKind::Other);
        assert_eq!(sink_kind(&node(&[])), OutputKind::Virtual);
    }

    // Without an ID of its own a USB device is named by the port it is in,
    // which starts with the PCI address of the USB controller.
    // covers: S174, S381
    #[test]
    fn a_usb_device_named_by_its_port_is_not_the_computers_own() {
        let name = "alsa_output.pci-0000_00_14.0-usb-0_3_1.0.analog-stereo";
        let node = Node {
            props: props(&[("node.name", name), ("device.id", "7")]),
            described: true,
            ..Node::default()
        };
        assert_eq!(sink_kind(&node), OutputKind::Other);
    }

    const CARD_SPEAKER: &str = "alsa_output.pci-0000_00_1f.3.HiFi__Speaker__sink";
    const CARD_JACK: &str = "alsa_output.pci-0000_00_1f.3.HiFi__Headphones__sink";

    /// The reference on a computer whose sound card has a sink for its speaker
    /// and one for its headphone jack, beside a display.
    fn card_reference(form_factor: Option<&str>) -> Option<String> {
        let mut graph = Graph::default();
        let names = [
            CARD_SPEAKER,
            CARD_JACK,
            "alsa_output.pci-0000_01_00.1.hdmi-stereo",
        ];
        for (id, name) in (1..).zip(names) {
            let mut extra = vec![("node.name", name), ("device.id", "7")];
            extra.extend(form_factor.map(|form| ("device.form-factor", form)));
            sink(&mut graph, id, &extra);
            info(&mut graph, id, &[]);
        }
        reference_output(&graph.listing().endpoints).map(str::to_owned)
    }

    // covers: S174, S381
    #[test]
    fn a_cards_headphone_sink_doesnt_take_the_reference_from_its_speaker_sink() {
        for form_factor in [Some("internal"), None] {
            let reference = card_reference(form_factor);
            assert_eq!(reference.as_deref(), Some(CARD_SPEAKER), "{form_factor:?}");
        }
    }

    type Props = &'static [(&'static str, &'static str)];

    /// A computer in a public report. Each sink is its node name, its
    /// properties there and the kind it is listed as, `None` when left out;
    /// product names and addresses are made up. No sink had a form factor.
    struct Machine {
        report: &'static str,
        sinks: &'static [(&'static str, Props, Option<OutputKind>)],
        reference: Option<&'static str>,
    }

    const MACHINES: [Machine; 12] = [
        // A tablet PC, PipeWire 0.3.60; its card has no form factor either.
        Machine {
            report: "github.com/seltzered/pw-dump_hp-elite-x2-g4",
            sinks: &[
                (
                    "alsa_output.pci-0000_00_1f.3-platform-skl_hda_dsp_generic.HiFi__hw_sofhdadsp_3__sink",
                    &[("device.api", "alsa"), ("alsa.id", "HDMI1 (*)")],
                    Some(OutputKind::Hdmi),
                ),
                (
                    "alsa_output.pci-0000_00_1f.3-platform-skl_hda_dsp_generic.HiFi__hw_sofhdadsp__sink",
                    &[("device.api", "alsa"), ("alsa.id", "HDA Analog (*)")],
                    Some(OutputKind::BuiltIn),
                ),
            ],
            reference: Some(
                "alsa_output.pci-0000_00_1f.3-platform-skl_hda_dsp_generic.HiFi__hw_sofhdadsp__sink",
            ),
        },
        // A laptop with two USB sound cards; its own card has no form factor.
        Machine {
            report: "github.com/BrucePerens/hams_open, audio_fixtures/devbox/pw-dump.json",
            sinks: &[
                (
                    "alsa_output.pci-0000_00_1f.3-platform-skl_hda_dsp_generic.HiFi__HDMI1__sink",
                    &[("device.api", "alsa"), ("alsa.id", "HDMI1 (*)")],
                    Some(OutputKind::Hdmi),
                ),
                (
                    "alsa_output.pci-0000_00_1f.3-platform-skl_hda_dsp_generic.HiFi__Speaker__sink",
                    &[("device.api", "alsa"), ("alsa.id", "HDA Analog (*)")],
                    Some(OutputKind::BuiltIn),
                ),
                (
                    "alsa_output.usb-Example_Codec-00.analog-stereo",
                    &[("device.api", "alsa"), ("alsa.id", "USB Audio")],
                    Some(OutputKind::Other),
                ),
            ],
            reference: Some(
                "alsa_output.pci-0000_00_1f.3-platform-skl_hda_dsp_generic.HiFi__Speaker__sink",
            ),
        },
        // A laptop, PipeWire 1.5.85: its card says "internal", the sink doesn't.
        Machine {
            report: "github.com/pop-os/cosmic-settings/issues/1841",
            sinks: &[(
                "alsa_output.pci-0000_00_1f.3.analog-stereo",
                &[
                    ("device.api", "alsa"),
                    ("device.bus", "pci"),
                    ("alsa.id", "ALC1220 Analog"),
                ],
                Some(OutputKind::BuiltIn),
            )],
            reference: Some("alsa_output.pci-0000_00_1f.3.analog-stereo"),
        },
        // PipeWire 1.6.6: no card has a form factor.
        Machine {
            report: "github.com/RobbyV2/Tributary, fixtures/pipewire/pw-dump-a2dp-streaming.json",
            sinks: &[(
                "alsa_output.pci-0000_06_00.6.analog-stereo",
                &[
                    ("device.api", "alsa"),
                    ("device.bus", "pci"),
                    ("alsa.id", "Generic_1"),
                ],
                Some(OutputKind::BuiltIn),
            )],
            reference: Some("alsa_output.pci-0000_06_00.6.analog-stereo"),
        },
        // A desktop with a display and a USB headset.
        Machine {
            report: "github.com/erkantaylan/motherapp, tools/audio/test/fixtures/pw-dump-monitor.txt",
            sinks: &[
                (
                    "alsa_output.pci-0000_00_1f.3.analog-stereo",
                    &[("device.api", "alsa"), ("alsa.id", "ALC1220 Analog")],
                    Some(OutputKind::BuiltIn),
                ),
                (
                    "alsa_output.pci-0000_01_00.1.hdmi-stereo-extra1",
                    &[("device.api", "alsa"), ("alsa.id", "Example Monitor")],
                    Some(OutputKind::Hdmi),
                ),
                (
                    "alsa_output.usb-Example_Headset-01.analog-stereo",
                    &[("device.api", "alsa"), ("alsa.id", "Example Headset")],
                    Some(OutputKind::Other),
                ),
            ],
            reference: Some("alsa_output.pci-0000_00_1f.3.analog-stereo"),
        },
        // A desktop with surround speakers, a display and a USB sound card.
        Machine {
            report: "github.com/SirJsus/ELENA, tests/datos/pw-dump-con-apps.json",
            sinks: &[
                (
                    "alsa_output.usb-Example_Codec-00.analog-stereo-output",
                    &[
                        ("device.api", "alsa"),
                        ("device.bus", "usb"),
                        ("alsa.id", "CODEC"),
                    ],
                    Some(OutputKind::Usb),
                ),
                (
                    "alsa_output.pci-0000_2d_00.1.hdmi-stereo-extra3",
                    &[
                        ("device.api", "alsa"),
                        ("device.bus", "pci"),
                        ("alsa.id", "HDMI"),
                    ],
                    Some(OutputKind::Hdmi),
                ),
                (
                    "alsa_output.pci-0000_2f_00.4.analog-surround-51",
                    &[
                        ("device.api", "alsa"),
                        ("device.bus", "pci"),
                        ("alsa.id", "Generic"),
                    ],
                    Some(OutputKind::BuiltIn),
                ),
            ],
            reference: Some("alsa_output.pci-0000_2f_00.4.analog-surround-51"),
        },
        // PipeWire 1.0.5: the computer's own card, "internal", plays to a
        // display, so only its sink's name tells the two apart.
        Machine {
            report: "github.com/wwmm/easyeffects/issues/3976",
            sinks: &[
                (
                    "alsa_output.pci-0000_00_1f.3.hdmi-stereo",
                    &[("device.api", "alsa"), ("alsa.id", "PCH")],
                    Some(OutputKind::Hdmi),
                ),
                (
                    "alsa_output.usb-Example_DAC-00.analog-stereo",
                    &[("device.api", "alsa"), ("alsa.id", "DAC")],
                    Some(OutputKind::Other),
                ),
            ],
            reference: None,
        },
        // A desktop whose own sound chip is on the USB bus, PipeWire 1.6.8.
        Machine {
            report: "github.com/VeigaPunk/shokunin-game-audio, corpus/live/r88-scout/raw/pw-dump-full.json",
            sinks: &[
                (
                    "alsa_output.pci-0000_01_00.1.hdmi-stereo",
                    &[
                        ("device.api", "alsa"),
                        ("device.bus", "pci"),
                        ("alsa.id", "NVidia"),
                    ],
                    Some(OutputKind::Hdmi),
                ),
                (
                    "alsa_output.usb-Generic_USB_Audio-00.HiFi__Speaker__sink",
                    &[
                        ("device.api", "alsa"),
                        ("device.bus", "usb"),
                        ("alsa.id", "Audio"),
                    ],
                    Some(OutputKind::Usb),
                ),
            ],
            reference: None,
        },
        // A desktop in the Pro Audio profile, PipeWire 1.2.3. The NVidia sink
        // is made up: a display whose ALSA ID doesn't say HDMI.
        Machine {
            report: "bbs.archlinux.org/viewtopic.php?id=299232",
            sinks: &[
                (
                    "alsa_output.pci-0000_01_00.1.pro-output-8",
                    &[("device.api", "alsa"), ("alsa.id", "NVidia")],
                    Some(OutputKind::Other),
                ),
                (
                    "alsa_output.pci-0000_0a_00.1.pro-output-8",
                    &[("device.api", "alsa"), ("alsa.id", "HDMI")],
                    Some(OutputKind::Hdmi),
                ),
                (
                    "alsa_output.pci-0000_0c_00.3.pro-output-0",
                    &[("device.api", "alsa"), ("alsa.id", "Generic")],
                    Some(OutputKind::BuiltIn),
                ),
            ],
            reference: Some("alsa_output.pci-0000_0c_00.3.pro-output-0"),
        },
        // A desktop on its S/PDIF output.
        Machine {
            report: "bbs.archlinux.org/viewtopic.php?id=265566",
            sinks: &[
                (
                    "alsa_output.pci-0000_0d_00.1.hdmi-stereo",
                    &[("device.api", "alsa"), ("alsa.id", "HDMI 0")],
                    Some(OutputKind::Hdmi),
                ),
                (
                    "alsa_output.pci-0000_0f_00.4.iec958-stereo",
                    &[("device.api", "alsa"), ("alsa.id", "ALC1220 Digital")],
                    Some(OutputKind::Other),
                ),
            ],
            reference: None,
        },
        // A Bluetooth headset, "headset" on its card only, playing music.
        Machine {
            report: "gitlab.gnome.org/GNOME/gnome-control-center/-/issues/2475",
            sinks: &[(
                "bluez_output.00_00_5E_00_53_01.1",
                &[
                    ("device.api", "bluez5"),
                    ("factory.name", "api.bluez5.a2dp.sink"),
                ],
                Some(OutputKind::Bluetooth),
            )],
            reference: None,
        },
        // Another one, in call mode.
        Machine {
            report: "bugs.launchpad.net/ubuntu/+source/pipewire/+bug/1993668",
            sinks: &[(
                "bluez_output.00_00_5E_00_53_02.1",
                &[
                    ("device.api", "bluez5"),
                    ("factory.name", "api.bluez5.sco.sink"),
                ],
                None,
            )],
            reference: None,
        },
    ];

    fn listed(sinks: &[(&str, Props, Option<OutputKind>)]) -> Vec<Endpoint> {
        let mut graph = Graph::default();
        for (id, (name, props, _)) in (1..).zip(sinks) {
            let mut extra = vec![("node.name", *name), ("device.id", "42")];
            extra.extend_from_slice(props);
            sink(&mut graph, id, &extra);
            info(&mut graph, id, &[]);
        }
        graph.listing().endpoints
    }

    // covers: S174, S381
    #[test]
    fn the_computers_own_output_is_the_reference_without_a_form_factor() {
        for machine in MACHINES {
            let listed = listed(machine.sinks);
            for (name, _, kind) in machine.sinks {
                let endpoint = listed.iter().find(|endpoint| endpoint.id == *name);
                let told = endpoint.map(|endpoint| endpoint.kind);
                assert_eq!(told, *kind, "{name}, {}", machine.report);
            }
            let reference = reference_output(&listed);
            assert_eq!(reference, machine.reference, "{}", machine.report);
        }
    }

    /// The sinks of a MacBook under Linux, PipeWire 1.2.4, whose card has no
    /// form factor (github.com/wwmm/easyeffects/issues/3402).
    const MACBOOK: [(&str, Props, Option<OutputKind>); 2] = [
        (
            "alsa_output.pci-0000_e6_00.3.Speakers",
            &[("device.api", "alsa"), ("alsa.id", "Audio")],
            Some(OutputKind::BuiltIn),
        ),
        (
            "alsa_output.pci-0000_e6_00.3.Headphones",
            &[("device.api", "alsa"), ("alsa.id", "Audio")],
            Some(OutputKind::BuiltIn),
        ),
    ];

    // A display's sink says what it is in its info, which follows the sink.
    // covers: S174, S381
    #[test]
    fn a_sink_is_not_the_computers_own_before_its_info() {
        const DISPLAY: &str = "alsa_output.pci-0000_01_00.1.pro-output-0";
        let mut graph = Graph::default();
        let kinds = |graph: &Graph| -> Vec<OutputKind> {
            let listed = graph.listing().endpoints;
            listed.iter().map(|endpoint| endpoint.kind).collect()
        };
        for (id, name) in [(1, CARD_SPEAKER), (2, DISPLAY)] {
            let sink = [
                ("media.class", SINK_CLASS),
                ("node.name", name),
                ("device.id", "42"),
            ];
            graph.add(id, Kind::Node, props(&sink));
        }
        assert_eq!(kinds(&graph), [OutputKind::Other; 2]);
        assert_eq!(reference_output(&graph.listing().endpoints), None);
        info(&mut graph, 2, &[("alsa.id", "HDMI 0")]);
        assert_eq!(kinds(&graph), [OutputKind::Other, OutputKind::Hdmi]);
        // The output list is read again, also when the info adds no property.
        let same = graph.nodes[&1].props.clone();
        assert!(graph.described(1, same.clone()));
        assert!(!graph.described(1, same));
        assert_eq!(kinds(&graph), [OutputKind::BuiltIn, OutputKind::Hdmi]);
    }

    // covers: S174, S381
    #[test]
    fn a_macbooks_headphone_sink_is_told_from_its_speakers() {
        let listed = listed(&MACBOOK);
        assert_eq!(reference_output(&listed), Some(MACBOOK[0].0));
        let kinds = listed.iter().map(|sink| sink.traits.mic_kind());
        assert!(kinds.eq([MicKind::Headphones, MicKind::Speaker]));
    }

    // covers: S174, S175
    #[test]
    fn a_delay_saved_on_the_computers_own_output_before_it_was_known_stays() {
        use crate::audio::outputs::{AirPlay, OutputPolicy};
        const BUDS: &str = "bluez_output.00_00_5E_00_53_01.1";
        let buds = (BUDS, MACHINES[10].sinks[0].1, None);
        let card = [
            (CARD_SPEAKER, MACHINES[1].sinks[1].1, None),
            (CARD_JACK, MACHINES[1].sinks[1].1, None),
        ];
        // The last one is a laptop that lists its speaker or its jack, whichever plays.
        for (own, sinks) in [
            (CARD_SPEAKER, vec![card[0], buds]),
            (CARD_SPEAKER, vec![card[0], card[1], buds]),
            (MACBOOK[0].0, vec![MACBOOK[0], MACBOOK[1], buds]),
            (CARD_JACK, vec![card[1], buds]),
        ] {
            for tuned in [120.0, -200.0] {
                let mut policy = OutputPolicy::new(AirPlay::Unavailable);
                for (id, delay_ms) in [(own, tuned), (BUDS, -150.0)] {
                    policy.set_delay_ms(id, delay_ms);
                    policy.set_enabled(id, true);
                }
                policy.set_listed(&listed(&sinks));
                assert_eq!(policy.reference(), None, "{own} at {tuned} ms");
                let first = f64::min(tuned, -150.0);
                assert_eq!(policy.hold_back_ms(own), tuned - first, "{own}");
                assert_eq!(policy.hold_back_ms(BUDS), -150.0 - first, "{own}");
            }
        }
    }

    // covers: S381
    #[test]
    fn calibration_leaves_out_a_cards_headphone_sink() {
        let kind = |name| {
            let mut graph = Graph::default();
            let form = ("device.form-factor", "internal");
            sink(
                &mut graph,
                1,
                &[("node.name", name), ("device.id", "7"), form],
            );
            graph.listing().endpoints[0].traits.mic_kind()
        };
        assert_eq!(kind(CARD_JACK), MicKind::Headphones);
        assert_eq!(kind(CARD_SPEAKER), MicKind::Speaker);
    }

    // covers: S381
    #[test]
    fn calibration_leaves_out_worn_and_virtual_sinks() {
        let mut graph = Graph::default();
        let device = ("device.id", "7");
        sink(&mut graph, 1, &[("node.name", "a-room"), device]);
        sink(
            &mut graph,
            2,
            &[
                ("node.name", "b-phones"),
                device,
                ("device.form-factor", "headphone"),
            ],
        );
        sink(
            &mut graph,
            3,
            &[
                ("node.name", "c-headset"),
                device,
                ("device.api", "bluez5"),
                ("device.form-factor", "headset"),
            ],
        );
        sink(&mut graph, 4, &[("node.name", "d-null-sink")]);
        sink(
            &mut graph,
            5,
            &[("node.name", "e-bt-speaker"), ("device.api", "bluez5")],
        );
        sink(
            &mut graph,
            6,
            &[("node.name", "f-usb-speaker"), ("device.bus", "usb")],
        );
        let kinds: Vec<MicKind> = graph
            .listing()
            .endpoints
            .iter()
            .map(|output| output.traits.mic_kind())
            .collect();
        assert_eq!(
            kinds,
            [
                MicKind::Speaker,
                MicKind::Headphones,
                MicKind::Headphones,
                MicKind::Virtual,
                MicKind::Speaker,
                MicKind::Speaker
            ]
        );
    }

    // covers: S380
    #[test]
    fn pulse_apps_are_owned_by_the_process_they_name() {
        let processes = ProcessTable::new([
            process(100, 1, "pipewire-pulse"),
            process(200, 1, "firefox"),
            process(300, 1, "mpv"),
        ]);
        let mut graph = Graph::default();
        graph.add(
            5,
            Kind::Client,
            props(&[
                ("pipewire.sec.pid", "100"),
                ("application.process.id", "200"),
            ]),
        );
        graph.add(6, Kind::Client, props(&[("pipewire.sec.pid", "300")]));
        graph.add(
            7,
            Kind::Client,
            props(&[
                ("pipewire.sec.pid", "100"),
                ("application.process.id", "999"),
            ]),
        );
        for (node, client) in [(10, "5"), (11, "6"), (12, "7")] {
            graph.add(
                node,
                Kind::Node,
                props(&[("media.class", STREAM_CLASS), ("client.id", client)]),
            );
        }
        assert_eq!(graph.owner_pid(10, &processes), Some(200));
        assert_eq!(graph.owner_pid(11, &processes), Some(300));
        // The app it names doesn't run.
        assert_eq!(graph.owner_pid(12, &processes), None);
    }

    /// AudioSync (pid 50) with a child (51), an app (60) with a child (61),
    /// each owning one stereo stream into sink 1; capture node 90.
    fn playing_graph() -> (Graph, ProcessTable) {
        let processes = ProcessTable::new([
            process(50, 1, "audiosync"),
            process(51, 50, "pw-play"),
            process(60, 1, "app"),
            process(61, 60, "app"),
        ]);
        let mut graph = Graph::default();
        sink(&mut graph, 1, &[("node.name", "as-a")]);
        graph.add(
            90,
            Kind::Node,
            props(&[
                ("media.class", "Stream/Input/Audio"),
                ("node.name", "audiosync-capture"),
            ]),
        );
        let ports = [MONITOR_PORTS, STREAM_PORTS, FRONT_PORTS].concat();
        for (index, channel) in ports.into_iter().enumerate() {
            graph.add(
                900 + index as u32,
                Kind::Port,
                props(&[
                    ("node.id", "90"),
                    ("port.direction", "in"),
                    ("audio.channel", channel),
                ]),
            );
        }
        for (stream, pid) in [(20_u32, 50_u32), (21, 51), (22, 60), (23, 61)] {
            let client = stream + 100;
            graph.add(
                client,
                Kind::Client,
                props(&[("pipewire.sec.pid", &pid.to_string())]),
            );
            graph.add(
                stream,
                Kind::Node,
                props(&[
                    ("media.class", STREAM_CLASS),
                    ("client.id", &client.to_string()),
                ]),
            );
            graph.nodes.get_mut(&stream).unwrap().running = true;
            for (index, channel) in ["FL", "FR"].into_iter().enumerate() {
                let port = stream * 10 + index as u32;
                graph.add(
                    port,
                    Kind::Port,
                    props(&[
                        ("node.id", &stream.to_string()),
                        ("port.direction", "out"),
                        ("audio.channel", channel),
                    ]),
                );
                graph.add(
                    port + 5000,
                    Kind::Link,
                    props(&[
                        ("link.output.node", &stream.to_string()),
                        ("link.output.port", &port.to_string()),
                        ("link.input.node", "1"),
                        ("link.input.port", "77"),
                    ]),
                );
            }
        }
        (graph, processes)
    }

    fn captured(graph: &Graph, processes: &ProcessTable, filter: &Filter) -> BTreeSet<u32> {
        graph
            .wanted_links(90, |id| {
                filter.takes(graph.owner_pid(id, processes), processes)
            })
            .into_iter()
            .map(|link| link.output_node)
            .collect()
    }

    /// [`playing_graph`] with `as-a` the default output and its monitor
    /// ports, AudioSync's streams moved to a second output, `as-b`.
    fn monitored_graph() -> (Graph, ProcessTable) {
        let (mut graph, processes) = playing_graph();
        graph.default_sink = Some("as-a".to_owned());
        sink(&mut graph, 2, &[("node.name", "as-b")]);
        for (index, channel) in ["FL", "FR"].into_iter().enumerate() {
            graph.add(
                10 + index as u32,
                Kind::Port,
                props(&[
                    ("node.id", "1"),
                    ("port.direction", "out"),
                    ("port.monitor", "true"),
                    ("audio.channel", channel),
                ]),
            );
        }
        for link in graph.links.values_mut() {
            if link.output_node == 20 || link.output_node == 21 {
                link.input_node = 2;
            }
        }
        (graph, processes)
    }

    /// The links of `kept` into the pair that plays.
    fn heard(graph: &Graph, kept: CaptureLinks) -> BTreeSet<Link> {
        let mut links = kept.links;
        links.retain(|link| {
            let port = graph.ports[&link.input_port].channel.as_str();
            STREAM_PORTS.contains(&port) != kept.front
        });
        links
    }

    fn routed(graph: &Graph, processes: &ProcessTable, filter: &Filter) -> BTreeSet<u32> {
        let kept = graph.capture_links(90, matches!(filter, Filter::Except(_)), |id| {
            filter.takes(graph.owner_pid(id, processes), processes)
        });
        heard(graph, kept)
            .into_iter()
            .map(|link| link.output_node)
            .collect()
    }

    // covers: S479
    #[test]
    fn the_whole_system_takes_the_default_outputs_monitor_while_audiosync_plays_elsewhere() {
        let (graph, processes) = monitored_graph();
        let kept = graph.capture_links(90, true, |id| {
            Filter::Except(50).takes(graph.owner_pid(id, &processes), &processes)
        });
        let links = heard(&graph, kept);
        let pairs: BTreeSet<(u32, u32)> = links
            .iter()
            .map(|link| (link.output_port, link.input_port))
            .collect();
        assert_eq!(pairs, BTreeSet::from([(10, 900), (11, 901)]));
        assert!(links.iter().all(|link| link.output_node == 1));
    }

    // covers: S479
    #[test]
    fn the_capture_keeps_stream_links_where_the_monitor_would_take_too_much_or_too_little() {
        let filter = Filter::Except(50);
        // AudioSync plays into the default output.
        let (graph, processes) = playing_graph();
        let mut with_default = graph.clone();
        with_default.default_sink = Some("as-a".to_owned());
        assert_eq!(
            routed(&with_default, &processes, &filter),
            BTreeSet::from([22, 23])
        );
        // An output of AudioSync's that is not linked yet and names no
        // output may land on the default one.
        let (mut graph, processes) = monitored_graph();
        graph.links.retain(|_, link| link.output_node != 21);
        assert_eq!(
            routed(&graph, &processes, &filter),
            BTreeSet::from([22, 23])
        );
        // A capture of apps never takes a whole output.
        let (graph, processes) = monitored_graph();
        assert_eq!(
            routed(&graph, &processes, &Filter::Trees(vec![60])),
            BTreeSet::from([22, 23])
        );
    }

    // An app in another output is linked beside the monitor, and an
    // AudioSync output pinned to another output keeps the monitor even
    // before it is linked, so neither change moves the default output's
    // audio to another route.
    // covers: S479
    #[test]
    fn streams_in_other_outputs_are_linked_beside_the_monitor() {
        let filter = Filter::Except(50);
        let (mut graph, processes) = monitored_graph();
        for link in graph.links.values_mut() {
            if link.output_node == 23 {
                link.input_node = 2;
            }
        }
        assert_eq!(routed(&graph, &processes, &filter), BTreeSet::from([1, 23]));
        let (mut graph, processes) = monitored_graph();
        graph
            .nodes
            .get_mut(&2)
            .unwrap()
            .props
            .insert("object.serial".to_owned(), "202".to_owned());
        graph
            .nodes
            .get_mut(&21)
            .unwrap()
            .props
            .insert("target.object".to_owned(), "202".to_owned());
        graph.links.retain(|_, link| link.output_node != 21);
        assert_eq!(routed(&graph, &processes, &filter), BTreeSet::from([1]));
    }

    // covers: S479, S487
    #[test]
    fn a_call_on_another_output_is_not_captured_and_keeps_the_monitor() {
        let (mut graph, processes) = monitored_graph();
        graph.nodes.get_mut(&1).unwrap().props =
            props(&[("media.class", SINK_CLASS), ("node.name", OWN_SINK)]);
        graph.default_sink = Some(OWN_SINK.to_owned());
        // Not moved yet: the monitor would carry the call.
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([23])
        );
        call_targets(&mut graph, "as-b");
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([23])
        );
        call_moved_to_another_output(&mut graph);
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([1])
        );
    }

    // The session manager moves a stream that names no output to each new
    // default, whose monitor would carry it until the capture noticed.
    // covers: S479, S487
    #[test]
    fn a_call_that_names_no_output_is_never_captured_from_a_new_defaults_monitor() {
        let (mut graph, processes) = monitored_graph();
        // The user picked another default, and only the call hasn't moved yet.
        call_moved_to_another_output(&mut graph);
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([23])
        );
        // Nor does one keep the call away that has left.
        call_targets(&mut graph, "as-gone");
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([23])
        );
        call_targets(&mut graph, "as-b");
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([1])
        );
    }

    // S487 points a call by the metadata; PipeWire gives a freed node ID to
    // the next stream.
    // covers: S479, S487
    #[test]
    fn a_target_in_the_metadata_counts_until_it_is_cleared_or_its_stream_goes() {
        let (mut graph, processes) = monitored_graph();
        call_moved_to_another_output(&mut graph);
        graph.set_target(22, Some("as-b"));
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([1])
        );
        graph.set_target(22, None);
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([23])
        );
        graph.set_target(22, Some("as-b"));
        let node = graph.nodes[&22].props.clone();
        graph.remove(22);
        graph.add(22, Kind::Node, node);
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([23])
        );
    }

    // covers: S487, S514
    #[test]
    fn a_call_app_that_plays_nowhere_yet_takes_the_capture_off_the_monitor() {
        let (graph, _) = monitored_graph();
        let processes = ProcessTable::new([
            process(50, 1, "audiosync"),
            process(51, 50, "pw-play"),
            process(60, 1, "app"),
            process(61, 60, "app"),
            process(70, 1, "call"),
        ]);
        assert_eq!(
            captured_without(&graph, &[70], &processes),
            BTreeSet::from([22, 23])
        );
        // Its first minute over, it is a recorder.
        let takes = |id| Filter::Except(50).takes(graph.owner_pid(id, &processes), &processes);
        let kept = graph.capture_links_leaving_out(90, true, takes, &[70], &[], &processes);
        let links = heard(&graph, kept);
        assert!(links.iter().all(|link| link.output_node == 1));
    }

    /// The next call of the same app, minutes after its first one.
    // covers: S487, S514
    #[test]
    fn an_app_that_played_in_a_call_is_awaited_at_each_later_one() {
        let (playing, processes) = monitored_graph();
        let mut silent = playing.clone();
        silent.remove(22);
        silent.remove(23);
        let first = Instant::now();
        let mut since = BTreeMap::new();
        let mut awaited = |graph: &Graph, seconds| {
            let now = first + Duration::from_secs(seconds);
            graph.awaited_calls(&[60], &mut since, now, &processes)
        };
        assert_eq!(awaited(&silent, 0), [60]);
        assert!(awaited(&silent, 61).is_empty(), "it only listened");
        awaited(&playing, 62);
        assert_eq!(awaited(&silent, 600), [60]);
    }

    // S473: the default stayed a real sink (the move to AudioSync's own sink
    // failed, or that sink went), so no target moves the call off it, and
    // the default output's monitor would carry the call to the speakers.
    // covers: S485
    #[test]
    fn a_call_that_stays_in_a_real_default_sink_is_not_captured_through_its_monitor() {
        let (mut graph, processes) = monitored_graph();
        sink(&mut graph, 5, &[("node.name", OWN_SINK)]);
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([23])
        );
    }

    // Until the first speaker is heard the default output is a real one, and
    // a call plays on it.
    // covers: S162, S479, S487
    #[test]
    fn a_call_in_the_default_output_is_not_in_its_monitor() {
        let (mut graph, processes) = monitored_graph();
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([23])
        );
        // AudioSync's own output, which the call is on its way out of.
        let own = &mut graph.nodes.get_mut(&1).unwrap().props;
        own.insert("node.name".to_owned(), OWN_SINK.to_owned());
        graph.default_sink = Some(OWN_SINK.to_owned());
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([23])
        );
    }

    /// Adds playback stream `stream`, with `extra` properties, linked into
    /// sink `into`.
    fn played_into(graph: &mut Graph, stream: u32, into: u32, extra: &[(&str, &str)]) {
        let mut all = props(&[("media.class", STREAM_CLASS)]);
        all.extend(props(extra));
        graph.add(stream, Kind::Node, all);
        for (index, channel) in ["FL", "FR"].into_iter().enumerate() {
            let port = stream * 10 + index as u32;
            graph.add(
                port,
                Kind::Port,
                props(&[
                    ("node.id", &stream.to_string()),
                    ("port.direction", "out"),
                    ("audio.channel", channel),
                ]),
            );
            graph.add(
                port + 6000,
                Kind::Link,
                props(&[
                    ("link.output.node", &stream.to_string()),
                    ("link.output.port", &port.to_string()),
                    ("link.input.node", &into.to_string()),
                    ("link.input.port", "78"),
                ]),
            );
        }
    }

    /// Moves [`monitored_graph`]'s call (app 60) to the second output, as its
    /// target does under S477.
    fn call_moved_to_another_output(graph: &mut Graph) {
        for link in graph.links.values_mut() {
            if link.output_node == 22 {
                link.input_node = 2;
            }
        }
    }

    /// Has the call (app 60) name output `name` as its own, as S487's key does.
    fn call_targets(graph: &mut Graph, name: &str) {
        let call = &mut graph.nodes.get_mut(&22).unwrap().props;
        call.insert("target.object".to_owned(), name.to_owned());
    }

    /// The sources of [`monitored_graph`]'s whole-system capture with app 60
    /// left out.
    fn captured_without_the_call(graph: &Graph, processes: &ProcessTable) -> BTreeSet<u32> {
        captured_without(graph, &[60], processes)
    }

    fn captured_without(
        graph: &Graph,
        left_out: &[u32],
        processes: &ProcessTable,
    ) -> BTreeSet<u32> {
        let kept = graph.capture_links_leaving_out(
            90,
            true,
            |id| Filter::Except(50).takes(graph.owner_pid(id, processes), processes),
            left_out,
            left_out,
            processes,
        );
        heard(graph, kept)
            .iter()
            .map(|link| link.output_node)
            .collect()
    }

    // A link carries nothing for a period after it is made, so the streams a
    // call leaves the capture with are linked before there is one.
    // covers: S521
    #[test]
    fn the_apps_own_streams_are_linked_before_a_call_and_the_call_never_with_one() {
        let (graph, processes) = monitored_graph();
        let kept = |left_out: &[u32]| {
            let takes = |id| Filter::Except(50).takes(graph.owner_pid(id, &processes), &processes);
            graph.capture_links_leaving_out(90, true, takes, left_out, left_out, &processes)
        };
        let before = kept(&[]);
        assert!(before.front, "the monitor plays");
        let own = |links: &BTreeSet<Link>| -> BTreeSet<(u32, u32)> {
            let own = links.iter().filter(|link| link.output_node != 1);
            own.map(|link| (link.output_port, link.input_port))
                .collect()
        };
        let other = BTreeSet::from([(230, 902), (231, 903)]);
        let mut all = BTreeSet::from([(220, 902), (221, 903)]);
        all.extend(&other);
        assert_eq!(own(&before.links), all);
        let during = kept(&[60]);
        assert!(!during.front);
        assert_eq!(own(&during.links), other);
        assert!(during.links.is_subset(&before.links), "none is made now");
    }

    // covers: S521
    #[test]
    fn a_new_player_reaches_its_output_before_the_capture() {
        let (mut graph, processes) = monitored_graph();
        graph.links.retain(|_, link| link.output_node != 22);
        let takes = |id| Filter::Except(50).takes(graph.owner_pid(id, &processes), &processes);
        let kept = graph.capture_links(90, true, takes);
        assert!(kept.links.iter().all(|link| link.output_node != 22));
    }

    // An equalizer sink that was the default: its playback stream, the other
    // half of the filter, plays AudioSync's copy and the call on to the
    // device. A filter-chain's two halves share a link group in their info
    // (Ubuntu 24.04, PipeWire 1.0.5); another filter reads the sink's
    // monitor.
    // covers: S479, S487
    #[test]
    fn an_equalizers_own_playback_is_never_captured() {
        let equalizer = || {
            let (mut graph, processes) = monitored_graph();
            for link in graph.links.values_mut() {
                if link.output_node == 21 || link.output_node == 22 {
                    link.input_node = 3;
                }
            }
            (graph, processes)
        };
        let (mut graph, processes) = equalizer();
        let half = |name: &'static str, serial: &'static str| {
            [
                ("object.serial", serial),
                ("factory.id", "6"),
                ("client.id", "72"),
                ("node.description", "Equalizer"),
                ("node.name", name),
            ]
        };
        sink(&mut graph, 3, &half("proof-eq", "89"));
        call_targets(&mut graph, "proof-eq");
        played_into(&mut graph, 30, 2, &half("proof-eq-output", "90"));
        for id in [3, 30] {
            info(
                &mut graph,
                id,
                &[("node.link-group", "filter-chain-4647-8")],
            );
        }
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([1])
        );
        let (mut graph, processes) = equalizer();
        sink(&mut graph, 3, &[("node.name", "eq")]);
        call_targets(&mut graph, "eq");
        played_into(&mut graph, 30, 2, &[]);
        for (index, channel) in ["FL", "FR"].into_iter().enumerate() {
            let (monitor, input) = (380 + index as u32, 390 + index as u32);
            graph.add(
                monitor,
                Kind::Port,
                props(&[
                    ("node.id", "3"),
                    ("port.direction", "out"),
                    ("port.monitor", "true"),
                    ("audio.channel", channel),
                ]),
            );
            graph.add(
                input,
                Kind::Port,
                props(&[
                    ("node.id", "30"),
                    ("port.direction", "in"),
                    ("audio.channel", channel),
                ]),
            );
            graph.add(
                6500 + index as u32,
                Kind::Link,
                props(&[
                    ("link.output.node", "3"),
                    ("link.output.port", &monitor.to_string()),
                    ("link.input.node", "30"),
                    ("link.input.port", &input.to_string()),
                ]),
            );
        }
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([1])
        );
    }

    /// The node's info event: all its properties, past the registry's.
    fn info(graph: &mut Graph, id: u32, extra: &[(&str, &str)]) {
        let mut all = graph.nodes[&id].props.clone();
        all.extend(props(extra));
        graph.described(id, all);
    }

    // The registry announces a filter-chain's halves with no link group and
    // with descriptions of their own; the link group comes in each node's
    // info a moment later. The playback stays out before and after.
    // covers: S479, S487
    #[test]
    fn an_equalizers_playback_stays_out_before_and_after_its_info() {
        let (mut graph, processes) = monitored_graph();
        for link in graph.links.values_mut() {
            if link.output_node == 21 || link.output_node == 22 {
                link.input_node = 3;
            }
        }
        let announced = |name: &'static str, description: &'static str| {
            [
                ("factory.id", "6"),
                ("client.id", "72"),
                ("node.description", description),
                ("node.name", name),
            ]
        };
        sink(&mut graph, 3, &announced("proof-eq", "Equalizer"));
        call_targets(&mut graph, "proof-eq");
        played_into(
            &mut graph,
            30,
            2,
            &announced("proof-eq-output", "Equalizer output"),
        );
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([1])
        );
        for id in [3, 30] {
            info(
                &mut graph,
                id,
                &[("node.link-group", "filter-chain-4647-8")],
            );
        }
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([1])
        );
    }

    // A line-in loopback the PulseAudio server made on the client that holds
    // a null sink of its own: it plays into the default output, so the
    // monitor carries it.
    // covers: S479
    #[test]
    fn a_loopback_beside_a_sink_of_the_same_client_is_captured() {
        let (mut graph, processes) = monitored_graph();
        call_moved_to_another_output(&mut graph);
        call_targets(&mut graph, "as-b");
        graph.add(130, Kind::Client, props(&[("pipewire.sec.pid", "7")]));
        sink(
            &mut graph,
            3,
            &[
                ("node.name", "null"),
                ("node.description", "Null Output"),
                ("client.id", "130"),
            ],
        );
        graph.add(
            31,
            Kind::Node,
            props(&[
                ("media.class", INPUT_STREAM_CLASS),
                ("client.id", "130"),
                ("node.link-group", "line-in"),
            ]),
        );
        played_into(
            &mut graph,
            30,
            1,
            &[
                ("client.id", "130"),
                ("node.description", "Loopback of line-in"),
                ("node.link-group", "line-in"),
            ],
        );
        for id in [3, 30] {
            info(&mut graph, id, &[]);
        }
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([1])
        );
    }

    // A phone playing to the computer over Bluetooth: the session manager
    // makes that stream and every hardware sink.
    // covers: S479
    #[test]
    fn a_stream_of_the_session_managers_client_is_captured() {
        let (mut graph, processes) = monitored_graph();
        call_moved_to_another_output(&mut graph);
        call_targets(&mut graph, "as-b");
        graph.add(140, Kind::Client, props(&[("pipewire.sec.pid", "8")]));
        graph
            .nodes
            .get_mut(&2)
            .unwrap()
            .props
            .insert("client.id".to_owned(), "140".to_owned());
        played_into(&mut graph, 32, 1, &[("client.id", "140")]);
        for id in [2, 32] {
            info(&mut graph, id, &[]);
        }
        assert_eq!(
            captured_without_the_call(&graph, &processes),
            BTreeSet::from([1])
        );
    }

    // covers: S479
    #[test]
    fn links_into_the_capture_itself_keep_the_monitor_route_open() {
        let (mut graph, processes) = monitored_graph();
        let made = graph.wanted_links(90, |id| id == 22 || id == 23);
        for (index, link) in made.into_iter().enumerate() {
            graph.links.insert(7000 + index as u32, link);
        }
        assert_eq!(
            routed(&graph, &processes, &Filter::Except(50)),
            BTreeSet::from([1])
        );
    }

    // covers: S10
    #[test]
    fn the_whole_system_leaves_out_audiosyncs_own_tree() {
        let (graph, processes) = playing_graph();
        let streams = captured(&graph, &processes, &Filter::Except(50));
        assert_eq!(streams, BTreeSet::from([22, 23]));
        let links = graph.wanted_links(90, |id| id == 22);
        assert_eq!(links.len(), 2);
        assert!(links.iter().all(|link| link.input_node == 90));
    }

    // covers: S380
    #[test]
    fn one_app_takes_its_tree_only() {
        let (graph, processes) = playing_graph();
        assert_eq!(
            captured(&graph, &processes, &Filter::Trees(vec![60])),
            BTreeSet::from([22, 23])
        );
        assert_eq!(
            captured(&graph, &processes, &Filter::Trees(vec![61])),
            BTreeSet::from([23])
        );
        assert!(captured(&graph, &processes, &Filter::Trees(vec![70])).is_empty());
    }

    // covers: S16
    #[test]
    fn mono_and_centre_go_to_both_sides_and_lfe_to_none() {
        assert_eq!(input_channels("MONO"), ["FL", "FR"]);
        assert_eq!(input_channels("FC"), ["FL", "FR"]);
        assert_eq!(input_channels("RL"), ["FL"]);
        assert_eq!(input_channels("SR"), ["FR"]);
        assert!(input_channels("LFE").is_empty());
    }

    // covers: S487
    #[test]
    fn capture_streams_are_followed_for_whether_they_run() {
        for class in [SINK_CLASS, STREAM_CLASS, INPUT_STREAM_CLASS] {
            assert!(follows_state(class), "{class}");
        }
        assert!(!follows_state(SOURCE_CLASSES[0]));
    }

    // covers: S487
    #[test]
    fn a_running_capture_of_an_outputs_monitor_is_no_app_listening() {
        let (mut graph, processes) = playing_graph();
        graph.add(
            30,
            Kind::Node,
            props(&[("media.class", INPUT_STREAM_CLASS), ("client.id", "122")]),
        );
        graph.add(
            3001,
            Kind::Link,
            props(&[
                ("link.output.node", "1"),
                ("link.output.port", "10"),
                ("link.input.node", "30"),
                ("link.input.port", "32"),
            ]),
        );
        graph.nodes.get_mut(&30).unwrap().running = true;
        assert_eq!(graph.listening_pids(&processes), Vec::<u32>::new());
    }

    /// `graph` with app 60's client recording a microphone, its process
    /// named `executable`.
    fn recording(executable: &str) -> (Graph, ProcessTable) {
        let (mut graph, _) = playing_graph();
        let processes = ProcessTable::new([process(60, 1, executable)]);
        graph.add(
            122,
            Kind::Client,
            props(&[("pipewire.sec.pid", "60"), ("application.process.id", "60")]),
        );
        graph.add(3, Kind::Node, props(&[("media.class", "Audio/Source")]));
        graph.add(
            30,
            Kind::Node,
            props(&[("media.class", INPUT_STREAM_CLASS), ("client.id", "122")]),
        );
        graph.add(
            3001,
            Kind::Link,
            props(&[
                ("link.output.node", "3"),
                ("link.output.port", "31"),
                ("link.input.node", "30"),
                ("link.input.port", "32"),
            ]),
        );
        graph.nodes.get_mut(&30).unwrap().running = true;
        (graph, processes)
    }

    // covers: S487
    #[test]
    fn a_noise_filter_the_daemon_runs_is_no_app_listening() {
        for executable in DAEMON_EXECUTABLES {
            let (graph, processes) = recording(executable);
            assert_eq!(graph.listening_pids(&processes), Vec::<u32>::new());
        }
    }

    // covers: S514
    #[test]
    fn a_capture_stream_that_starts_recording_a_source_wakes_the_check_once() {
        let (mut graph, _) = recording("call");
        assert!(graph.take_new_recording());
        assert!(!graph.take_new_recording(), "one wake per stream");
        graph.nodes.get_mut(&30).unwrap().running = false;
        assert!(
            !graph.take_new_recording(),
            "a stream that stops wakes nothing"
        );
        graph.nodes.get_mut(&30).unwrap().running = true;
        assert!(
            graph.take_new_recording(),
            "it wakes again when it runs again"
        );
    }

    // Until it is pointed at the call's output, a call's stream that starts
    // after its microphone opened plays into the monitor the capture takes.
    // covers: S487, S514
    #[test]
    fn a_playback_stream_that_starts_during_a_recording_wakes_the_check_once() {
        let started = |graph: &mut Graph, id: u32| {
            let voice = props(&[("media.class", STREAM_CLASS), ("client.id", "122")]);
            graph.add(id, Kind::Node, voice);
            graph.take_new_recording()
        };
        let (mut graph, _) = recording("call");
        assert!(graph.take_new_recording());
        assert!(started(&mut graph, 24));
        assert!(!graph.take_new_recording(), "one wake per stream");
        graph.nodes.get_mut(&30).unwrap().running = false;
        assert!(!started(&mut graph, 25), "nothing is recorded");
    }

    // PipeWire gives a freed node ID to the next node.
    // covers: S487, S514
    #[test]
    fn a_stream_that_takes_over_a_gone_ones_id_wakes_the_check() {
        let voice = || props(&[("media.class", STREAM_CLASS), ("client.id", "122")]);
        let (mut graph, _) = recording("call");
        graph.add(24, Kind::Node, voice());
        assert!(graph.take_new_recording());
        graph.remove(24);
        graph.add(24, Kind::Node, voice());
        assert!(graph.take_new_recording());
    }

    // covers: S487
    #[test]
    fn an_effects_app_with_a_sink_or_source_of_its_own_is_no_app_listening() {
        for class in [SINK_CLASS, SOURCE_CLASSES[0], SOURCE_CLASSES[1]] {
            let (mut graph, processes) = recording("effects");
            assert_eq!(graph.listening_pids(&processes), vec![60]);
            graph.add(
                40,
                Kind::Node,
                props(&[("media.class", class), ("client.id", "122")]),
            );
            assert_eq!(
                graph.listening_pids(&processes),
                Vec::<u32>::new(),
                "{class}"
            );
        }
    }

    // covers: S487
    #[test]
    fn a_running_capture_stream_from_a_source_is_an_app_listening() {
        let (mut graph, processes) = playing_graph();
        graph.add(3, Kind::Node, props(&[("media.class", "Audio/Source")]));
        // App 60's capture stream (node 30) from the source, AudioSync's own
        // (node 90) left unlinked.
        graph.add(
            30,
            Kind::Node,
            props(&[("media.class", "Stream/Input/Audio"), ("client.id", "122")]),
        );
        graph.add(
            3001,
            Kind::Link,
            props(&[
                ("link.output.node", "3"),
                ("link.output.port", "31"),
                ("link.input.node", "30"),
                ("link.input.port", "32"),
            ]),
        );
        assert_eq!(graph.listening_pids(&processes), Vec::<u32>::new());
        graph.nodes.get_mut(&30).unwrap().running = true;
        assert_eq!(graph.listening_pids(&processes), vec![60]);
        assert_eq!(graph.streams_of(&[60], &processes), vec![22]);
    }

    // covers: S487
    #[test]
    fn a_new_stream_on_a_reused_node_id_is_pointed_again() {
        let (mut graph, processes) = playing_graph();
        let serial = |graph: &mut Graph, value: &str| {
            let node = graph.nodes.get_mut(&22).unwrap();
            node.props.insert("object.serial".into(), value.into());
        };
        serial(&mut graph, "220");
        let mut targeted = BTreeMap::new();
        assert_eq!(
            graph.to_target(&mut targeted, &[60], &processes, Some("as-a")),
            vec![22]
        );
        assert_eq!(
            graph.to_target(&mut targeted, &[60], &processes, Some("as-a")),
            Vec::<u32>::new()
        );
        // The stream ended and PipeWire gave its ID to the app's next one.
        serial(&mut graph, "231");
        assert_eq!(
            graph.to_target(&mut targeted, &[60], &processes, Some("as-a")),
            vec![22]
        );
        assert_eq!(
            graph.to_target(&mut targeted, &[60], &processes, None),
            vec![22]
        );
        assert!(targeted.is_empty());
    }

    // covers: S487, S511
    #[test]
    fn a_stream_pointed_at_a_sink_that_left_is_pointed_at_the_next() {
        let (mut graph, processes) = playing_graph();
        let node = graph.nodes.get_mut(&22).unwrap();
        node.props.insert("object.serial".into(), "220".into());
        let mut targeted = BTreeMap::new();
        let mut point = |sink| graph.to_target(&mut targeted, &[60], &processes, sink);
        assert_eq!(point(Some("headset.a2dp")), vec![22]);
        assert_eq!(point(Some("headset.a2dp")), Vec::<u32>::new());
        // The headset went hands-free: its stereo sink is gone.
        assert_eq!(point(Some("headset.sco")), vec![22]);
        assert_eq!(point(None), vec![22]);
        assert_eq!(point(None), Vec::<u32>::new());
    }

    // covers: S487, S511
    #[test]
    fn a_call_back_in_our_own_sink_is_pointed_again() {
        let (mut graph, processes) = playing_graph();
        let node = graph.nodes.get_mut(&22).unwrap();
        node.props.insert("object.serial".into(), "220".into());
        let mut targeted = BTreeMap::new();
        assert_eq!(
            graph.to_target(&mut targeted, &[60], &processes, Some("as-a")),
            vec![22]
        );
        // The user moved the call to a sink that left since, so the session
        // manager links it to the default sink, ours, where nobody hears it.
        sink(&mut graph, 2, &[("node.name", OWN_SINK)]);
        for link in [5220, 5221] {
            graph.links.get_mut(&link).unwrap().input_node = 2;
        }
        assert_eq!(
            graph.to_target(&mut targeted, &[60], &processes, Some("as-a")),
            vec![22]
        );
    }

    // covers: S511
    #[test]
    fn the_sink_for_a_call_is_the_one_pipewire_ranks_first_but_ours() {
        let mut graph = Graph::default();
        sink(
            &mut graph,
            1,
            &[("node.name", OWN_SINK), ("priority.session", "3000")],
        );
        sink(
            &mut graph,
            2,
            &[("node.name", "speakers"), ("priority.session", "1000")],
        );
        sink(
            &mut graph,
            3,
            &[
                ("node.name", "headset.sco"),
                ("factory.name", "api.bluez5.sco.sink"),
                ("priority.session", "2000"),
            ],
        );
        assert_eq!(graph.call_sink().as_deref(), Some("headset.sco"));
        graph.remove(3);
        assert_eq!(graph.call_sink().as_deref(), Some("speakers"));
        graph.remove(2);
        assert_eq!(graph.call_sink(), None);
    }

    // covers: S382
    #[test]
    fn endpoint_audio_names_the_running_streams_on_each_output() {
        let (mut graph, processes) = playing_graph();
        graph.nodes.get_mut(&23).unwrap().running = false;
        graph.nodes.get_mut(&1).unwrap().volume = Some(endpoint_volume(true, &[0.125, 0.0]));
        let audio = graph.endpoint_audio(&processes);
        assert_eq!(audio.len(), 1);
        assert_eq!(audio[0].active_pids, [50, 51, 60]);
        assert!(audio[0].virtual_device);
        assert!(!audio[0].audible());
        assert_eq!(graph.session_pids(&processes), [50, 51, 60, 61]);
    }

    // covers: S499, S496
    #[test]
    fn a_written_slider_reads_back_as_predicted_and_in_the_db_of_its_channel_volume() {
        for percent in 0..=100_u8 {
            let level = f32::from(percent) / 100.0;
            let read = endpoint_volume(false, &[linear_volume(level); 2]).level;
            assert_eq!(reads_back(level), read);
            let db = 20.0 * f64::from(linear_volume(level)).log10();
            let reading = system_level(read);
            assert!(percent == 0 || (reading.db - db).abs() < 1e-3, "{percent}");
        }
    }

    // covers: S496
    #[test]
    fn a_level_set_keeps_the_balance_of_the_channels() {
        assert_eq!(balanced(&[0.5, 0.125], 1.0), [1.0, 0.25]);
        assert_eq!(balanced(&[0.5, 0.125], 0.5), [0.125, 0.03125]);
        assert_eq!(balanced(&[0.5, 0.125], 0.0), [0.0, 0.0]);
        assert_eq!(balanced(&[0.0, 0.0], 1.0), [1.0, 1.0]);
        assert_eq!(balanced(&[], 1.0), [1.0]);
    }

    // covers: S496
    #[test]
    fn the_balance_is_learned_from_the_user_and_never_from_a_write_of_ours() {
        let start = Instant::now();
        let mut balance = Balance::default();
        balance.seen(&[0.5, 0.125], start);
        assert_eq!(balance.write(0.01, start), [1e-6, 2.5e-7]);
        // The device rounds the quiet channel to 0, and says so twice.
        let later = start + LATE_WRITE * 2;
        balance.seen(&[1e-6, 0.0], start);
        balance.seen(&[1e-6, 0.0], later);
        assert_eq!(balance.write(1.0, later), [1.0, 0.25]);
        let user = later + LATE_WRITE * 2;
        balance.seen(&[0.25, 0.5], user);
        assert_eq!(balance.write(1.0, user), [0.5, 1.0]);
    }

    // covers: S498
    #[test]
    fn a_level_the_channels_already_read_as_writes_them_as_they_are() {
        let start = Instant::now();
        let mut balance = Balance::default();
        let over = [3.375, 1.0];
        balance.seen(&over, start);
        assert_eq!(balance.write(1.0, start), over);
        let lower = balance.write(0.5, start);
        assert!((lower[0] - 0.125).abs() < 1e-6, "{lower:?}");
        // The last write counts before it shows, and no longer than that.
        assert_eq!(balance.write(0.5, start), lower);
        assert_eq!(balance.write(1.0, start)[0], 1.0);
        assert_eq!(balance.write(1.0, start + LATE_WRITE * 2), over);
    }

    // covers: S499
    #[test]
    fn past_100_percent_the_slider_stops_and_the_decibels_go_on() {
        let over = heard_level(1.0, 3.375);
        assert_eq!(over.position, 1.0);
        assert!((over.db - 10.57).abs() < 0.01, "{}", over.db);
        assert_eq!(heard_level(0.5, 0.125), system_level(0.5));
    }

    #[test]
    fn volume_is_shown_on_the_cubic_scale() {
        let volume = endpoint_volume(false, &[0.125, 0.064]);
        assert!((volume.level - 0.5).abs() < 1e-6);
        assert!((linear_volume(0.5) - 0.125).abs() < 1e-6);
        assert_eq!(linear_volume(2.0), 1.0);
    }

    // covers: S472
    #[test]
    fn a_level_written_reads_back_as_the_same_remembered_level() {
        // A drift of 0.001 would read as a level changed in the system, and
        // the remembered level would never go back on.
        for percent in 0..=100_u8 {
            let level = f32::from(percent) / 100.0;
            let read = endpoint_volume(false, &[linear_volume(level); 2]).level;
            assert!((read - level).abs() < 1e-4, "{level} reads {read}");
        }
    }

    // covers: S381
    #[test]
    fn removing_a_sink_says_the_listing_changed() {
        let mut graph = Graph::default();
        sink(&mut graph, 1, &[("node.name", "as-a")]);
        graph.add(2, Kind::Port, props(&[("node.id", "1")]));
        assert!(!graph.remove(2));
        assert!(graph.remove(1));
        assert!(graph.listing().endpoints.is_empty());
    }

    // covers: S62
    #[test]
    fn an_output_plays_at_its_own_format_or_its_properties() {
        let mut graph = Graph::default();
        sink(
            &mut graph,
            1,
            &[("audio.rate", "44100"), ("audio.position", "FL,FR,FC")],
        );
        assert_eq!(graph.sink_format(1), (44_100, 3));
        graph.nodes.get_mut(&1).unwrap().format = Some((96_000, 2));
        assert_eq!(graph.sink_format(1), (96_000, 2));
        assert_eq!(graph.sink_format(9), (48_000, 2));
    }

    // covers: S62
    #[test]
    fn an_output_past_64_channels_plays_on_its_first_64() {
        let mut graph = Graph::default();
        sink(&mut graph, 1, &[("audio.channels", "128")]);
        assert_eq!(graph.sink_format(1), (48_000, 64));
        graph.nodes.get_mut(&1).unwrap().format = Some((96_000, 128));
        assert_eq!(graph.sink_format(1), (96_000, 64));
    }

    // covers: S232
    #[test]
    fn the_default_input_is_found_by_name() {
        let mut graph = Graph::default();
        graph.add(
            3,
            Kind::Node,
            props(&[
                ("media.class", "Audio/Source"),
                ("node.name", "sco"),
                ("factory.name", "api.bluez5.sco.source"),
            ]),
        );
        assert!(graph.default_input().is_none());
        graph.default_source = Some("sco".to_owned());
        assert_eq!(graph.default_input().map(|(id, _)| id), Some(3));
        assert!(graph.default_input_hands_free());
    }

    // covers: S14
    #[test]
    fn inputs_offer_every_channel_and_skip_hands_free() {
        let mut graph = Graph::default();
        graph.add(
            1,
            Kind::Node,
            props(&[
                ("media.class", "Audio/Source"),
                ("node.name", "mic"),
                ("audio.position", "[ FL FR RL RR ]"),
            ]),
        );
        graph.add(
            2,
            Kind::Node,
            props(&[
                ("media.class", "Audio/Source"),
                ("node.name", "sco"),
                ("factory.name", "api.bluez5.sco.source"),
            ]),
        );
        let inputs = graph.inputs();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].id.as_deref(), Ok("mic"));
        assert_eq!(inputs[0].properties.as_ref().unwrap().channels, Some(4));
    }

    // covers: S417
    #[test]
    fn a_saved_input_that_is_hands_free_or_missing_is_refused_as_not_connected() {
        let mut graph = Graph::default();
        graph.add(
            1,
            Kind::Node,
            props(&[("media.class", "Audio/Source"), ("node.name", "mic")]),
        );
        graph.add(
            2,
            Kind::Node,
            props(&[
                ("media.class", "Audio/Source"),
                ("node.name", "sco"),
                ("factory.name", "api.bluez5.sco.source"),
            ]),
        );
        assert!(graph.capture_input("mic").is_ok());
        assert_eq!(
            graph.capture_input("sco").err(),
            Some(BackendError::InputGone)
        );
        assert_eq!(
            graph.capture_input("gone").err(),
            Some(BackendError::InputGone)
        );
    }

    // covers: S14
    #[test]
    fn inputs_offer_at_most_64_channels() {
        let mut graph = Graph::default();
        graph.add(
            1,
            Kind::Node,
            props(&[
                ("media.class", "Audio/Source"),
                ("node.name", "madi"),
                ("audio.channels", "128"),
            ]),
        );
        let inputs = graph.inputs();
        assert_eq!(inputs[0].properties.as_ref().unwrap().channels, Some(64));
    }
}
