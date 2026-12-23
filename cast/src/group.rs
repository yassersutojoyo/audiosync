//! Cast groups (C89 to C103): the member list from the multizone namespace
//! and the addresses a group session follows while its leader changes.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Map, Value};

use crate::device_keys::OwnRecords;
use crate::discovery::DeviceId;
use crate::discovery::host_name::HostName;
use crate::media::device_text;

/// One member of a group as the multizone namespace names it (C94).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupMember {
    /// `deviceId` as sent.
    pub device_id: String,
    /// `deviceId` read as a UUID, for the match against discovered `id`s
    /// (C95); `None` when it is not one.
    pub id: Option<DeviceId>,
    pub name: Option<String>,
}

impl GroupMember {
    fn from_value(value: &Value) -> Option<GroupMember> {
        let device_id = value.get("deviceId")?.as_str()?.to_owned();
        Some(GroupMember {
            id: DeviceId::parse(&device_id),
            name: value.get("name").and_then(Value::as_str).map(device_text),
            device_id,
        })
    }

    /// Whether `device_id` names this member: as UUIDs when both read as
    /// one, so case and dashes don't matter (C95), else as text.
    pub fn is(&self, device_id: &str) -> bool {
        match (self.id, DeviceId::parse(device_id)) {
            (Some(mine), Some(theirs)) => mine == theirs,
            _ => self.device_id.eq_ignore_ascii_case(device_id),
        }
    }
}

/// A message on the multizone namespace (C94, C96).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MultizoneMessage {
    /// `MULTIZONE_STATUS`: the whole list.
    Status(Vec<GroupMember>),
    /// `DEVICE_ADDED` or `DEVICE_UPDATED`.
    Upsert(GroupMember),
    /// `DEVICE_REMOVED`.
    Removed(String),
    /// Any other type, or one of the above without the fields it needs;
    /// logged only.
    Other(String),
}

impl MultizoneMessage {
    pub fn from_payload(kind: &str, payload: &Map<String, Value>) -> MultizoneMessage {
        let other = || MultizoneMessage::Other(device_text(kind));
        match kind {
            "MULTIZONE_STATUS" => payload
                .get("status")
                .and_then(|status| status.get("devices"))
                .and_then(Value::as_array)
                .map_or_else(other, |devices| {
                    MultizoneMessage::Status(
                        devices.iter().filter_map(GroupMember::from_value).collect(),
                    )
                }),
            "DEVICE_ADDED" | "DEVICE_UPDATED" => payload
                .get("device")
                .and_then(GroupMember::from_value)
                .map_or_else(other, MultizoneMessage::Upsert),
            "DEVICE_REMOVED" => payload
                .get("deviceId")
                .and_then(Value::as_str)
                .map_or_else(other, |id| MultizoneMessage::Removed(id.to_owned())),
            _ => other(),
        }
    }
}

/// The most members a group's list keeps; a home group is a handful of
/// speakers, so a longer list is a hostile or broken leader.
pub const MAX_GROUP_MEMBERS: usize = 64;

/// A group's members as the session knows them: unknown until the first
/// message that names some (C94).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemberList {
    members: Option<Vec<GroupMember>>,
}

impl MemberList {
    pub fn new() -> MemberList {
        MemberList::default()
    }

    /// `None` while no message has named the members.
    pub fn members(&self) -> Option<&[GroupMember]> {
        self.members.as_deref()
    }

    /// Applies a message; true when the list changed. `Other` changes
    /// nothing (C96).
    pub fn apply(&mut self, message: &MultizoneMessage) -> bool {
        let before = self.members.clone();
        match message {
            MultizoneMessage::Status(members) => {
                let kept = members.len().min(MAX_GROUP_MEMBERS);
                self.members = Some(members[..kept].to_vec());
            }
            MultizoneMessage::Upsert(member) => {
                let list = self.members.get_or_insert_with(Vec::new);
                let full = list.len() >= MAX_GROUP_MEMBERS;
                match list.iter_mut().find(|known| known.is(&member.device_id)) {
                    Some(known) => *known = member.clone(),
                    None if !full => list.push(member.clone()),
                    None => {}
                }
            }
            MultizoneMessage::Removed(device_id) => {
                if let Some(list) = &mut self.members {
                    list.retain(|known| !known.is(device_id));
                }
            }
            MultizoneMessage::Other(_) => {}
        }
        self.members != before
    }
}

/// The addresses a group session uses, kept current by the host from the
/// group's latest records (C90) and its members' (C103).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupAddresses {
    /// The group's own addresses and port: where its leader is now.
    pub group: Vec<SocketAddr>,
    /// The addresses of the discovered devices that match a member (C95).
    pub members: Vec<IpAddr>,
    /// Where the session last connected, for the host's list to keep (C90).
    pub reached: Option<SocketAddr>,
    /// The host name typed for the device (C18).
    pub name: Option<HostName>,
    /// The device's `id`, once a browse found it.
    pub id: Option<DeviceId>,
    /// Each address a device's records in view give, with that device (C18).
    pub announced: BTreeMap<SocketAddr, DeviceId>,
}

impl GroupAddresses {
    /// Leaves out where another device's records say that one is (C18).
    pub(crate) fn leave_others(&mut self) {
        let (id, announced) = (self.id, &self.announced);
        (self.group).retain(|address| {
            id.is_none()
                || announced
                    .get(address)
                    .is_none_or(|&there| Some(there) == id)
        });
    }

    /// What the device's own records in view say about `address`.
    pub(crate) fn own_records(&self, address: SocketAddr) -> OwnRecords {
        let own = |id: &DeviceId| Some(*id) == self.id;
        if self.announced.get(&address).is_some_and(own) {
            OwnRecords::Here
        } else if self.announced.values().any(own) {
            OwnRecords::Elsewhere
        } else {
            OwnRecords::Unseen
        }
    }
}

/// [`GroupAddresses`] shared between the host, which updates them as
/// discovery reports, and the session, which reads them on every connect.
#[derive(Clone, Debug, Default)]
pub struct GroupRecords(Arc<Mutex<GroupAddresses>>);

/// The same shared records, not equal contents.
impl PartialEq for GroupRecords {
    fn eq(&self, other: &GroupRecords) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl GroupRecords {
    pub fn new(group: Vec<SocketAddr>) -> GroupRecords {
        GroupRecords(Arc::new(Mutex::new(GroupAddresses {
            group,
            ..GroupAddresses::default()
        })))
    }

    pub fn get(&self) -> GroupAddresses {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set_members(&self, members: Vec<IpAddr>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .members = members;
    }

    pub fn set_reached(&self, address: SocketAddr) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reached = Some(address);
    }

    /// Where the session last connected, with the device's `id`; `None` until
    /// a browse found it.
    pub(crate) fn reached(&self) -> Option<(DeviceId, SocketAddr)> {
        let shared = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        shared.id.zip(shared.reached)
    }

    pub(crate) fn exchange(&self, with: impl FnOnce(&mut GroupAddresses)) {
        with(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// Where to connect now, with a typed host name looked up again (C18):
    /// it blocks for that, no longer than `selected` stays set.
    pub(crate) fn look_up(&self, selected: &AtomicBool) -> Vec<SocketAddr> {
        if let Some(mut name) = self.get().name
            && let Some(at) = name.look_up_while(selected)
        {
            self.exchange(|shared| {
                // The name itself says the device has left there.
                if at != name.at && shared.reached == Some(name.at) {
                    shared.reached = None;
                }
                name.moved(at, &mut shared.group);
                shared.name = Some(name);
                shared.leave_others();
            });
        }
        self.get().group
    }

    /// Every address the stream server answers for this group (C103).
    pub fn allowed(&self) -> Vec<IpAddr> {
        let addresses = self.get();
        let mut allowed: Vec<IpAddr> = addresses.group.iter().map(SocketAddr::ip).collect();
        allowed.extend(addresses.members);
        allowed.sort();
        allowed.dedup();
        allowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(n: usize) -> GroupMember {
        GroupMember {
            device_id: format!("member-{n}"),
            id: None,
            name: None,
        }
    }

    #[test]
    fn the_member_list_stops_at_its_cap() {
        let mut list = MemberList::new();
        for n in 0..10_000 {
            list.apply(&MultizoneMessage::Upsert(member(n)));
        }
        assert_eq!(list.members().map(<[_]>::len), Some(MAX_GROUP_MEMBERS));
        let renamed = GroupMember {
            name: Some("Kitchen".to_owned()),
            ..member(0)
        };
        assert!(list.apply(&MultizoneMessage::Upsert(renamed)));
        list.apply(&MultizoneMessage::Removed("member-1".to_owned()));
        assert!(list.apply(&MultizoneMessage::Upsert(member(20_000))));
        assert_eq!(list.members().map(<[_]>::len), Some(MAX_GROUP_MEMBERS));

        let mut status = MemberList::new();
        status.apply(&MultizoneMessage::Status((0..10_000).map(member).collect()));
        assert_eq!(status.members().map(<[_]>::len), Some(MAX_GROUP_MEMBERS));
    }
}
