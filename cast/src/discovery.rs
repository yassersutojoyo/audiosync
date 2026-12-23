//! Cast devices on the local network (section 2): the DNS-SD records of
//! `_googlecast._tcp`, their TXT keys, and one list of devices keyed by
//! their `id`.
//!
//! Everything here is plain data in and out, so it is tested without a
//! network; [`mdns`] feeds it from a live browser.

pub mod host_name;
pub mod mdns;
pub mod reach;

use std::collections::BTreeMap;
use std::fmt;
use std::iter;
use std::net::{IpAddr, SocketAddr};

use self::host_name::{HostName, Resolver};
use crate::group::{GroupMember, GroupRecords};
use crate::media::device_text;

/// The service the sender browses for (C10).
pub const SERVICE_TYPE: &str = "_googlecast._tcp.local.";
/// The port single devices announce; any other marks a group (C14, C15).
pub const DEVICE_PORT: u16 = 8009;

/// One resolved DNS-SD instance: its full name, the SRV port, the raw TXT
/// strings and the addresses of its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceRecord {
    pub fullname: String,
    pub port: u16,
    pub txt: Vec<Vec<u8>>,
    pub addresses: Vec<IpAddr>,
}

/// What a browser reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowseEvent {
    Resolved(ServiceRecord),
    /// The instance's records went away, and the device is announced under
    /// another instance name, as after a rename (C116).
    Renamed {
        from: String,
        record: ServiceRecord,
    },
    /// The instance's records expired or a goodbye arrived (C17).
    Removed {
        fullname: String,
    },
}

/// The TXT strings of an instance as `key=value` pairs (C12). Keys compare
/// without case, as RFC 6763 §6.4 asks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Txt {
    entries: Vec<(String, Vec<u8>)>,
}

impl Txt {
    /// Parses raw TXT strings. A string without `=` is skipped, and so is
    /// one whose key isn't text; for a repeated key the first one counts.
    pub fn parse(strings: &[Vec<u8>]) -> Txt {
        let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
        for string in strings {
            let Some(split) = string.iter().position(|&byte| byte == b'=') else {
                continue;
            };
            let Ok(key) = std::str::from_utf8(&string[..split]) else {
                continue;
            };
            if key.is_empty() || entries.iter().any(|(k, _)| k.eq_ignore_ascii_case(key)) {
                continue;
            }
            entries.push((key.to_ascii_lowercase(), string[split + 1..].to_vec()));
        }
        Txt { entries }
    }

    pub fn get(&self, key: &str) -> Option<&[u8]> {
        self.entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.as_slice())
    }

    /// A value as text; bytes that aren't UTF-8 become U+FFFD, and the
    /// text is filtered as all device text is (C136).
    pub fn text(&self, key: &str) -> Option<String> {
        self.get(key)
            .map(|value| device_text(&String::from_utf8_lossy(value)))
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(key, _)| key.as_str())
    }
}

/// A device's `id` TXT value: a UUID (C13).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceId(pub [u8; 16]);

impl DeviceId {
    /// 32 hex digits, with or without the dashes of the 8-4-4-4-12 form.
    pub fn parse(text: &str) -> Option<DeviceId> {
        let dashed = text.len() == 36;
        if dashed {
            let groups: Vec<usize> = text.split('-').map(str::len).collect();
            if groups != [8, 4, 4, 4, 12] {
                return None;
            }
        }
        let digits: Vec<u8> = text.bytes().filter(|&byte| byte != b'-').collect();
        if digits.len() != 32 || (!dashed && text.len() != 32) {
            return None;
        }
        let mut id = [0u8; 16];
        for (slot, pair) in id.iter_mut().zip(digits.as_chunks::<2>().0) {
            let high = (pair[0] as char).to_digit(16)?;
            let low = (pair[1] as char).to_digit(16)?;
            *slot = (high * 16 + low) as u8;
        }
        Some(DeviceId(id))
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// The hex form, so a logged list change reads like the TXT `id`.
impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// A single device, or a Cast group, which plays as one target (C3, C14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Single,
    Group,
}

/// What kind of device it is, which its row's glyph shows (C138).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProductKind {
    Tv,
    /// A set-top box or streaming stick, such as a Chromecast.
    SetTop,
    /// A smart or wireless speaker, or a Cast group.
    Speaker,
    /// A soundbar or an AV receiver.
    Soundbar,
    Computer,
    Unknown,
}

/// The models C139 rule 2 names, lowercase.
const MODEL_KINDS: [(&str, ProductKind); 18] = [
    ("chromecast", ProductKind::SetTop),
    ("chromecast hd", ProductKind::SetTop),
    ("chromecast ultra", ProductKind::SetTop),
    ("eureka dongle", ProductKind::SetTop),
    ("shield android tv", ProductKind::SetTop),
    ("chromecast audio", ProductKind::Speaker),
    ("google home", ProductKind::Speaker),
    ("google home mini", ProductKind::Speaker),
    ("google nest mini", ProductKind::Speaker),
    ("nest audio", ProductKind::Speaker),
    ("nest wifi point", ProductKind::Speaker),
    ("google nest hub", ProductKind::Speaker),
    ("google nest hub max", ProductKind::Speaker),
    ("lenovo smart display 7", ProductKind::Speaker),
    ("lenovo smart display 10", ProductKind::Speaker),
    ("tpm191e", ProductKind::Tv),
    ("v705-h3", ProductKind::Tv),
    ("d24f-j09", ProductKind::Tv),
];

/// One Cast device as the host lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct CastDevice {
    pub id: DeviceId,
    /// The DNS-SD instance it was found under, for removals.
    pub instance: String,
    /// `fn`, the name the user set.
    pub name: Option<String>,
    /// `md`; `None` shows as an unknown model, never as an error.
    pub model: Option<String>,
    /// `ve`, for diagnostics only.
    pub version: Option<String>,
    /// `ic`, a path on the device; not fetched by this version.
    pub icon_path: Option<String>,
    /// `ca`, for the log only: nothing depends on it (C13, C89).
    pub capabilities: Option<String>,
    pub kind: DeviceKind,
    pub port: u16,
    pub addresses: Vec<IpAddr>,
    /// The keys this version does not read (`ca` among them), for the log.
    pub other_keys: Vec<String>,
}

const READ_KEYS: [&str; 5] = ["id", "fn", "md", "ve", "ic"];

/// Why a resolved instance is not a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Skipped {
    /// Not under `_googlecast._tcp.local.`.
    OtherService,
    /// An instance under a subtype (C11).
    Subtype,
    /// `id` missing or not a UUID (C13).
    BadId,
    /// No address to connect to.
    NoAddress,
    /// The list is full; no listed device leaves for a new one (C108).
    ListFull,
    /// Another instance names a listed device's `id` (C116).
    OtherInstance,
}

impl CastDevice {
    /// The device a resolved instance describes (C11 to C14).
    pub fn from_record(record: &ServiceRecord) -> Result<CastDevice, Skipped> {
        let name = record.fullname.to_ascii_lowercase();
        let name = name.strip_suffix('.').unwrap_or(&name);
        let service = SERVICE_TYPE.trim_end_matches('.');
        let Some(instance) = name.strip_suffix(service) else {
            return Err(Skipped::OtherService);
        };
        if instance.is_empty() {
            return Err(Skipped::OtherService);
        }
        if instance.ends_with("._sub.") || instance == "_sub." {
            return Err(Skipped::Subtype);
        }
        let txt = Txt::parse(&record.txt);
        let id = txt
            .text("id")
            .and_then(|id| DeviceId::parse(&id))
            .ok_or(Skipped::BadId)?;
        if record.addresses.is_empty() {
            return Err(Skipped::NoAddress);
        }
        let kind = if record.port == DEVICE_PORT {
            DeviceKind::Single
        } else {
            DeviceKind::Group
        };
        Ok(CastDevice {
            id,
            instance: record.fullname.clone(),
            name: txt.text("fn"),
            model: txt.text("md"),
            version: txt.text("ve"),
            icon_path: txt.text("ic"),
            capabilities: txt.text("ca"),
            kind,
            port: record.port,
            addresses: ordered(&record.addresses),
            other_keys: txt
                .keys()
                .filter(|key| !READ_KEYS.contains(key))
                .map(str::to_owned)
                .collect(),
        })
    }

    /// Its kind, from its record alone (C138, C139).
    pub fn product(&self) -> ProductKind {
        if self.kind == DeviceKind::Group {
            return ProductKind::Speaker;
        }
        let Some(model) = self
            .model
            .as_deref()
            .map(|model| model.trim().to_ascii_lowercase())
            .filter(|model| !model.is_empty())
        else {
            return ProductKind::Unknown;
        };
        if let Some((_, kind)) = MODEL_KINDS.iter().find(|(name, _)| *name == model) {
            return *kind;
        }
        if ["soundbar", "sound bar", "soundbase"]
            .iter()
            .any(|word| model.contains(word))
            || model.starts_with("vsx-")
            || model.starts_with("pioneer vsx-")
        {
            return ProductKind::Soundbar;
        }
        let tv_word = model.split([' ', '-', '_']).any(|word| word == "tv");
        if model.starts_with("bravia") || tv_word {
            return ProductKind::Tv;
        }
        ProductKind::Speaker
    }

    /// What a group announces, for the debug log (C89); `None` for a single
    /// device.
    pub fn group_log_line(&self) -> Option<String> {
        (self.kind == DeviceKind::Group).then(|| {
            format!(
                "Cast group {} on port {}: ca={} md={}",
                self.id,
                self.port,
                self.capabilities.as_deref().unwrap_or("-"),
                self.model.as_deref().unwrap_or("-"),
            )
        })
    }

    /// Where to connect, in the order to try (C15, C16): IPv4 first, then
    /// IPv6, each on the announced port.
    pub fn socket_addresses(&self) -> Vec<SocketAddr> {
        self.addresses
            .iter()
            .map(|&ip| SocketAddr::new(ip, self.port))
            .collect()
    }
}

/// IPv4 before IPv6, each in a fixed order, without repeats (C16).
/// Link-local IPv6 addresses are left out: without their interface scope,
/// which this list doesn't carry, no connection to them can be made.
fn ordered(addresses: &[IpAddr]) -> Vec<IpAddr> {
    let mut list: Vec<IpAddr> = addresses
        .iter()
        .copied()
        .filter(|ip| !matches!(ip, IpAddr::V6(v6) if (v6.segments()[0] & 0xffc0) == 0xfe80))
        .collect();
    list.sort_by_key(|ip| (ip.is_ipv6(), *ip));
    list.dedup();
    list
}

/// The addresses of the device's records, `worked` first when it is one of
/// them and the device is no group (C16, C90).
fn in_use(device: &CastDevice, worked: SocketAddr) -> Vec<SocketAddr> {
    let mut addresses = device.socket_addresses();
    if device.kind != DeviceKind::Group
        && let Some(at) = addresses.iter().position(|&known| known == worked)
    {
        addresses[..=at].rotate_right(1);
    }
    addresses
}

/// The most devices the list holds (C108). Far above the Cast devices of a
/// home, and it keeps a host announcing made-up ones from growing the list,
/// and each event's lookup in it, without end.
pub const MAX_DEVICES: usize = 128;

/// How the host's list names a device (C16, C18).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeviceKey {
    Id(DeviceId),
    /// Added by address while multicast DNS is blocked, until a browse finds
    /// its `id`.
    Manual(SocketAddr),
}

/// One entry of the list.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub key: DeviceKey,
    /// `None` for a manual entry no browse has found yet.
    pub device: Option<CastDevice>,
    /// Where to connect, the address that last worked first.
    pub addresses: Vec<SocketAddr>,
    pub online: bool,
    pub in_session: bool,
    /// The address a device added by address was typed as.
    typed: Option<SocketAddr>,
}

impl Entry {
    /// Its device's kind; unknown for a single one added by address that no
    /// browse has found yet (C139 rule 6).
    pub fn product(&self) -> ProductKind {
        match &self.device {
            Some(device) => device.product(),
            None if self.is_group() => ProductKind::Speaker,
            None => ProductKind::Unknown,
        }
    }

    /// Whether its record's port, or the typed one before any, marks a
    /// group (C14).
    pub fn is_group(&self) -> bool {
        match &self.device {
            Some(device) => device.kind == DeviceKind::Group,
            None => self.typed.is_some_and(|typed| typed.port() != DEVICE_PORT),
        }
    }
}

/// Which list changes are a device announcing itself again (C81): found,
/// back after its records went away (C17), or at other addresses, as a
/// group whose leader handed over (C90). A re-resolve at the same
/// addresses, such as a TXT change, is not.
#[derive(Debug, Default)]
pub struct Announcements(BTreeMap<DeviceId, Vec<SocketAddr>>);

impl Announcements {
    /// The device `change` announces, if any, read after `list` applied it.
    pub fn note(&mut self, list: &DeviceList, change: &ListEvent) -> Option<DeviceId> {
        let id_of = |key: DeviceKey| match key {
            DeviceKey::Id(id) => Some(id),
            DeviceKey::Manual(_) => None,
        };
        let (gone, found) = match *change {
            ListEvent::Offline(key) | ListEvent::Removed(key) => (id_of(key), None),
            ListEvent::Added(key) | ListEvent::Updated(key) => (None, id_of(key)),
            ListEvent::Identified { id, .. } => (None, Some(id)),
            _ => (None, None),
        };
        if let Some(id) = gone {
            self.0.remove(&id);
        }
        let id = found?;
        let mut addresses = list.get(DeviceKey::Id(id))?.addresses.clone();
        addresses.sort();
        (self.0.insert(id, addresses.clone()) != Some(addresses)).then_some(id)
    }
}

/// A change of the list.
#[derive(Clone, Debug, PartialEq)]
pub enum ListEvent {
    Added(DeviceKey),
    Updated(DeviceKey),
    /// A manual entry turned out to be this device (C18).
    Identified {
        from: SocketAddr,
        id: DeviceId,
    },
    /// Its records went away during a session; it stays listed (C17).
    Offline(DeviceKey),
    Removed(DeviceKey),
    Skipped(Skipped),
}

/// The host's device list: one entry per `id`, however many interfaces and
/// addresses it is seen on (C16).
#[derive(Debug, Default)]
pub struct DeviceList {
    entries: Vec<Entry>,
    /// How many times a session opened or closed on each device added by
    /// address.
    session_changes: Vec<(SocketAddr, u64)>,
    /// By the address it was typed as, each device added by address that a
    /// browse found: its `id`, and where a session last reached it (C18).
    found: BTreeMap<SocketAddr, (DeviceId, Option<SocketAddr>)>,
    /// By the address its first lookup found, each host name typed for a
    /// device (C18).
    names: BTreeMap<SocketAddr, HostName>,
}

impl DeviceList {
    pub fn new() -> DeviceList {
        DeviceList::default()
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn get(&self, key: DeviceKey) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.key == key)
    }

    /// The single device a group member names (C95): its `deviceId` read
    /// as a UUID equals the device's `id`.
    pub fn member(&self, member: &GroupMember) -> Option<&Entry> {
        let id = member.id?;
        self.get(DeviceKey::Id(id))
            .filter(|entry| entry.device.is_some() && !entry.is_group())
    }

    fn get_mut(&mut self, key: DeviceKey) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|entry| entry.key == key)
    }

    /// The device whose records in view say it is at `address`.
    pub fn at(&self, address: SocketAddr) -> Option<DeviceId> {
        (self.entries.iter())
            .filter(|entry| entry.online)
            .filter_map(|entry| entry.device.as_ref())
            .find(|device| device.socket_addresses().contains(&address))
            .map(|device| device.id)
    }

    /// The `id` of the device under `key`, once a browse found it.
    fn id_of(&self, key: DeviceKey) -> Option<DeviceId> {
        match key {
            DeviceKey::Id(id) => Some(id),
            DeviceKey::Manual(typed) => self.found.get(&typed).map(|&(id, _)| id),
        }
    }

    /// `key`, or the `id` a browse has listed that device under since (C18).
    pub fn key_now(&self, key: DeviceKey) -> DeviceKey {
        match self.id_of(key) {
            Some(id) if self.get(key).is_none() => DeviceKey::Id(id),
            _ => key,
        }
    }

    /// Adds a device by address, keyed by that address (C18), offline until
    /// [`DeviceList::set_reachable`] says a check reached it: no record
    /// vouches for it. An address and port a listed device already has, or
    /// was added by before, names that device instead: `Updated` with its
    /// key, and nothing is added (C16).
    pub fn add_manual(&mut self, address: SocketAddr) -> ListEvent {
        let found = (self.found.get(&address)).map(|&(id, _)| DeviceKey::Id(id));
        let known = |entry: &Entry| entry.typed == Some(address) || Some(entry.key) == found;
        let index = (self.entries.iter()).position(known).or_else(|| {
            let is_there = |entry: &Entry| {
                (entry.device.as_ref())
                    .is_some_and(|device| device.socket_addresses().contains(&address))
                    || (entry.typed).is_some_and(|typed| self.typed_at(typed) == address)
            };
            // Another device answers there now if a browse found the one added.
            (self.entries.iter()).position(|entry| found.is_none() && is_there(entry))
        });
        if let Some(index) = index {
            let key = self.entries[index].key;
            if let DeviceKey::Id(id) = key {
                self.found_as(address, id);
                if self.entries[index].typed.is_none() {
                    self.entries[index].typed = Some(address);
                    self.place(index, address);
                }
            }
            return ListEvent::Updated(key);
        }
        let key = DeviceKey::Manual(address);
        self.entries.push(Entry {
            key,
            device: None,
            addresses: self.where_is(key, address, None),
            online: false,
            in_session: false,
            typed: Some(address),
        });
        ListEvent::Added(key)
    }

    /// The device added at `typed` was typed as the name `host`, which
    /// `resolver` looks up again at every check and every connect of a
    /// session (C18).
    pub fn set_host_name(&mut self, typed: SocketAddr, host: &str, resolver: Resolver) {
        if self.names.contains_key(&typed) {
            return;
        }
        let host = host.to_owned();
        let name = HostName {
            host,
            at: typed,
            resolver,
        };
        self.names.insert(typed, name);
        // Its first lookup is newer than where an earlier run reached it.
        self.reached_at(typed, None);
    }

    /// Where a session of an earlier run last reached the device added as
    /// `typed`, which [`DeviceList::found_as`] named; a host name says it
    /// itself (C18).
    pub fn reached_before(&mut self, typed: SocketAddr, at: Option<SocketAddr>) {
        if at.is_some() && !self.names.contains_key(&typed) {
            self.reached_at(typed, at);
        }
    }

    fn reached_at(&mut self, typed: SocketAddr, at: Option<SocketAddr>) {
        if let Some((_, reached)) = self.found.get_mut(&typed) {
            *reached = at;
        }
        if let Some(index) = (self.entries.iter()).position(|entry| entry.typed == Some(typed)) {
            self.place(index, typed);
        }
    }

    /// Where the latest lookup found the name typed for the device added at
    /// `typed`, or `typed` itself.
    fn typed_at(&self, typed: SocketAddr) -> SocketAddr {
        self.names.get(&typed).map_or(typed, |name| name.at)
    }

    /// The name typed for the device added at `typed` was looked up again.
    fn looked_up(&mut self, typed: SocketAddr, at: SocketAddr) {
        let was = self.typed_at(typed);
        let Some(name) = self.names.get_mut(&typed).filter(|_| was != at) else {
            return;
        };
        name.at = at;
        // The name itself says the device has left there.
        if let Some((_, reached)) = self.found.get_mut(&typed) {
            *reached = reached.filter(|&reached| reached != was);
        }
        if let Some(index) = (self.entries.iter()).position(|entry| entry.typed == Some(typed)) {
            self.place(index, typed);
        }
    }

    /// Hands the session on `key` the addresses to connect to, and takes in
    /// where it last connected and what it looked up (C18, C90, C111).
    pub fn follow(&mut self, key: DeviceKey, records: &GroupRecords) {
        records.exchange(|shared| {
            if let Some(reached) = shared.reached {
                self.remember_address(key, reached);
            }
            let typed = self.get(key).and_then(|entry| entry.typed);
            if let (Some(typed), Some(name)) = (typed, &shared.name) {
                self.looked_up(typed, name.at);
            }
            shared.name = typed.and_then(|typed| self.names.get(&typed).cloned());
            if let Some(entry) = self.get(key).filter(|entry| !entry.addresses.is_empty()) {
                shared.group.clone_from(&entry.addresses);
            }
            shared.id = self.id_of(key);
            shared.announced = (self.entries.iter())
                .filter(|entry| entry.online)
                .filter_map(|entry| entry.device.as_ref())
                .flat_map(|device| {
                    device
                        .socket_addresses()
                        .into_iter()
                        .zip(iter::repeat(device.id))
                })
                .collect();
            shared.leave_others();
        });
    }

    /// Where the device added as `typed`, now under `key`, is: where its
    /// records in view say, then where a session last reached it, then where
    /// it was typed, the last two only while no other device's records say
    /// it is there (C18). A group is only where its records say, while there
    /// are any (C90).
    fn where_is(
        &self,
        key: DeviceKey,
        typed: SocketAddr,
        records: Option<&CastDevice>,
    ) -> Vec<SocketAddr> {
        let mut addresses = records.map_or_else(Vec::new, CastDevice::socket_addresses);
        if records.is_some_and(|device| device.kind == DeviceKind::Group) {
            return addresses;
        }
        let at = self.typed_at(typed);
        let reached = (self.found.get(&typed)).and_then(|&(_, reached)| reached);
        let known = [reached.unwrap_or(at), at];
        // It has not moved, so its record's other addresses are left alone (C116).
        if addresses.iter().any(|address| known.contains(address)) {
            addresses.retain(|address| known.contains(address));
            addresses.sort_by_key(|&address| address != known[0]);
        }
        let id = self.id_of(key);
        for address in known {
            let others = self.at(address).is_some_and(|there| Some(there) != id);
            if !addresses.contains(&address) && (id.is_none() || !others) {
                addresses.push(address);
            }
        }
        addresses
    }

    /// Puts the entry added as `typed` where it is by now.
    fn place(&mut self, index: usize, typed: SocketAddr) {
        let entry = &self.entries[index];
        let records = entry.device.as_ref().filter(|_| entry.online);
        self.entries[index].addresses = self.where_is(entry.key, typed, records);
    }

    /// [`DeviceList::place`] for every device added by address, after
    /// another one's records changed.
    fn place_typed(&mut self) {
        for index in 0..self.entries.len() {
            if let Some(typed) = self.entries[index].typed {
                self.place(index, typed);
            }
        }
    }

    /// What a check of a device added by address found: online when it
    /// reached the device. `Updated` when that changes the entry; nothing
    /// for another key, or while a session holds it, whose own health
    /// decides (C17).
    pub fn set_reachable(&mut self, address: SocketAddr, reached: bool) -> Option<ListEvent> {
        let key = DeviceKey::Manual(address);
        let entry = self.get_mut(key)?;
        let reached = reached && !entry.addresses.is_empty();
        if entry.in_session || entry.online == reached {
            return None;
        }
        entry.online = reached;
        Some(ListEvent::Updated(key))
    }

    /// The addresses the device `id` was added by, for the user's Remove.
    pub fn typed_for(&self, id: DeviceId) -> Vec<SocketAddr> {
        (self.found.iter())
            .filter(|(_, found)| found.0 == id)
            .map(|(&typed, _)| typed)
            .collect()
    }

    /// Takes back a device added by address that no browse has found yet;
    /// one a browse found stays, keyed by its `id` (C18), and is from then
    /// on where its records say (C15).
    pub fn remove_manual(&mut self, address: SocketAddr) -> Option<ListEvent> {
        self.found.remove(&address);
        self.names.remove(&address);
        let index = (self.entries.iter()).position(|entry| entry.typed == Some(address))?;
        let entry = &mut self.entries[index];
        if let Some(device) = &entry.device {
            entry.addresses = device.socket_addresses();
            entry.typed = None;
            return None;
        }
        self.entries.remove(index);
        Some(ListEvent::Removed(DeviceKey::Manual(address)))
    }

    /// Marks whether a session with the device is open (C17). A device
    /// added by address stays listed when it ends: only the user takes it
    /// back.
    pub fn set_in_session(&mut self, key: DeviceKey, open: bool) {
        let mut gone = false;
        let mut changed = false;
        if let Some(entry) = self.get_mut(key) {
            changed = entry.in_session != open;
            entry.in_session = open;
            gone = !open && !entry.online && matches!(key, DeviceKey::Id(_));
        }
        if changed && let DeviceKey::Manual(address) = key {
            match self
                .session_changes
                .iter_mut()
                .find(|(known, _)| *known == address)
            {
                Some((_, count)) => *count += 1,
                None => self.session_changes.push((address, 1)),
            }
        }
        if gone {
            self.entries.retain(|entry| entry.key != key);
        }
    }

    /// How many times a session opened or closed on the device added by
    /// `address`: a check that started under another count is stale.
    pub fn session_changes(&self, address: SocketAddr) -> u64 {
        self.session_changes
            .iter()
            .find(|(known, _)| *known == address)
            .map_or(0, |&(_, count)| count)
    }

    /// Moves the address that worked to the front (C16). A group keeps the
    /// order of its records, which follow its leader (C90), and a device
    /// added by address the order of C18.
    pub fn remember_address(&mut self, key: DeviceKey, address: SocketAddr) {
        let Some(index) = self.entries.iter().position(|entry| entry.key == key) else {
            return;
        };
        let entry = &mut self.entries[index];
        if let Some(typed) = entry.typed {
            if let Some((_, reached)) = self.found.get_mut(&typed) {
                *reached = Some(address);
            }
            self.place(index, typed);
        } else if !entry.is_group()
            && let Some(at) = entry.addresses.iter().position(|&known| known == address)
        {
            entry.addresses[..=at].rotate_right(1);
        }
    }

    pub fn apply(&mut self, event: BrowseEvent) -> ListEvent {
        match event {
            BrowseEvent::Resolved(record) => match CastDevice::from_record(&record) {
                Ok(device) => self.resolved(device),
                Err(skipped) => ListEvent::Skipped(skipped),
            },
            BrowseEvent::Renamed { from, record } => {
                if let Some(known) = (self.entries.iter_mut())
                    .filter_map(|entry| entry.device.as_mut())
                    .find(|known| known.instance.eq_ignore_ascii_case(&from))
                {
                    known.instance.clone_from(&record.fullname);
                }
                self.apply(BrowseEvent::Resolved(record))
            }
            BrowseEvent::Removed { fullname } => self.removed(&fullname),
        }
    }

    /// The records that came last say where a device is: an older record of
    /// another one that names the same address is out of date (C18).
    fn resolved(&mut self, device: CastDevice) -> ListEvent {
        let (key, given) = (DeviceKey::Id(device.id), device.socket_addresses());
        let change = self.take_in(device);
        if matches!(change, ListEvent::Skipped(_)) {
            return change;
        }
        for entry in self.entries.iter_mut().filter(|entry| entry.key != key) {
            entry.addresses.retain(|known| !given.contains(known));
            if let Some(device) = &mut entry.device {
                let port = device.port;
                (device.addresses).retain(|&ip| !given.contains(&SocketAddr::new(ip, port)));
            }
        }
        self.place_typed();
        change
    }

    fn take_in(&mut self, device: CastDevice) -> ListEvent {
        let id = device.id;
        let key = DeviceKey::Id(id);
        let fresh = device.socket_addresses();
        let listed = self.entries.iter().position(|entry| entry.key == key);
        // One whose records went away takes any instance of its `id`.
        if (listed.map(|index| &self.entries[index]))
            .filter(|entry| entry.online)
            .and_then(|entry| entry.device.as_ref())
            .is_some_and(|known| !known.instance.eq_ignore_ascii_case(&device.instance))
        {
            return ListEvent::Skipped(Skipped::OtherInstance);
        }
        let manual = self.entries.iter().position(|entry| match entry.key {
            DeviceKey::Manual(address) => match self.id_of(entry.key) {
                Some(known) => known == id,
                None => fresh.contains(&self.typed_at(address)),
            },
            DeviceKey::Id(_) => false,
        });
        if let Some(index) = manual {
            // The listed device was added again at the address it has now:
            // the two entries are one (C16).
            let known = listed.map(|listed| self.entries.remove(listed));
            let shifted = listed.is_some_and(|listed| listed < index);
            let entry = &mut self.entries[index - usize::from(shifted)];
            let DeviceKey::Manual(from) = entry.key else {
                unreachable!("position matched a manual key");
            };
            if let Some(known) = known {
                entry.typed = known.typed.or(entry.typed);
                entry.in_session |= known.in_session;
            }
            entry.key = key;
            self.found_as(from, id);
            self.take_records(key, device);
            return ListEvent::Identified { from, id };
        }
        if listed.is_some() {
            self.take_records(key, device);
            return ListEvent::Updated(key);
        }
        if self.entries.len() >= MAX_DEVICES {
            return ListEvent::Skipped(Skipped::ListFull);
        }
        self.entries.push(Entry {
            key,
            device: Some(device),
            addresses: fresh,
            online: true,
            in_session: false,
            typed: None,
        });
        ListEvent::Added(key)
    }

    /// A browse found the device added as `typed` to be `id`, now or before a
    /// relaunch: from then on no other device is taken for it (C18).
    pub fn found_as(&mut self, typed: SocketAddr, id: DeviceId) {
        let found = self.found.entry(typed).or_insert((id, None));
        if found.0 != id {
            *found = (id, None);
        }
    }

    /// Puts the device listed under `key` where its latest records say.
    fn take_records(&mut self, key: DeviceKey, device: CastDevice) {
        let typed = self.get(key).and_then(|entry| entry.typed);
        let typed = typed.map(|typed| self.where_is(key, typed, Some(&device)));
        if let Some(entry) = self.get_mut(key) {
            entry.addresses = typed.unwrap_or_else(|| match entry.addresses.first() {
                Some(&worked) => in_use(&device, worked),
                None => device.socket_addresses(),
            });
            entry.device = Some(device);
            entry.online = true;
        }
    }

    fn removed(&mut self, fullname: &str) -> ListEvent {
        let Some(index) = self.entries.iter().position(|entry| {
            entry
                .device
                .as_ref()
                .is_some_and(|device| device.instance.eq_ignore_ascii_case(fullname))
        }) else {
            return ListEvent::Skipped(Skipped::OtherService);
        };
        let key = self.entries[index].key;
        let change = if self.entries[index].in_session {
            self.entries[index].online = false;
            ListEvent::Offline(key)
        } else {
            self.entries.remove(index);
            ListEvent::Removed(key)
        };
        self.place_typed();
        change
    }
}
