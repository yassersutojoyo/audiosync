//! Discovery (section 2): records of `_googlecast._tcp` from the `mdns-sd`
//! crate's own types, injected through a channel, become devices and one
//! list keyed by `id`. No test browses the real network.

mod common;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use audiosync_cast::discovery::mdns::{
    CONFIRM_WAIT, LocalNet, MdnsBrowser, browse_event, on_local_link,
};
use audiosync_cast::discovery::reach::{CHECK_INTERVAL, Reachability, connects};
use audiosync_cast::discovery::{
    Announcements, BrowseEvent, CastDevice, DEVICE_PORT, DeviceId, DeviceKey, DeviceKind,
    DeviceList, ListEvent, MAX_DEVICES, SERVICE_TYPE, ServiceRecord, Skipped, Txt,
};
use audiosync_cast::group::{GroupRecords, MemberList, MultizoneMessage};
use audiosync_cast::media::{IdleReason, MediaStatus};
use audiosync_cast::status::ReceiverStatus;
use common::{Behavior, FakeDevice};
use mdns_sd::{ServiceEvent, ServiceInfo, TxtProperty};
use serde_json::json;

const ID: &str = "3f2a8c41d27e4b8f9a06c1d5e7f80b12";

fn resolved(instance: &str, port: u16, addresses: &[IpAddr], txt: &[(&str, &str)]) -> ServiceEvent {
    let txt: Vec<TxtProperty> = txt.iter().map(TxtProperty::from).collect();
    let info = ServiceInfo::new(
        SERVICE_TYPE,
        instance,
        "speaker.local.",
        addresses,
        port,
        txt,
    )
    .expect("a valid service");
    ServiceEvent::ServiceResolved(Box::new(info.as_resolved_service()))
}

fn v4(last: u8) -> IpAddr {
    IpAddr::from([192, 0, 2, last])
}

/// The link [`v4`] addresses are on, as this computer's own (C135).
fn test_net() -> Vec<LocalNet> {
    vec![LocalNet {
        address: v4(1),
        prefix: 24,
    }]
}

fn record(fullname: &str, port: u16, txt: &[&[u8]]) -> ServiceRecord {
    ServiceRecord {
        fullname: fullname.to_owned(),
        port,
        txt: txt.iter().map(|s| s.to_vec()).collect(),
        addresses: vec![v4(10)],
    }
}

// covers: C10, C15
#[test]
fn a_resolved_instance_becomes_a_device_with_its_announced_address_and_port() {
    assert_eq!(SERVICE_TYPE, "_googlecast._tcp.local.");
    let (send, receive) = mpsc::channel();
    let mut browser = MdnsBrowser::from_events(receive).with_local_nets(test_net());
    send.send(ServiceEvent::SearchStarted(SERVICE_TYPE.to_owned()))
        .expect("send");
    send.send(resolved(
        "Chromecast-3f2a",
        8009,
        &[v4(10)],
        &[
            ("id", ID),
            ("fn", "Living Room"),
            ("md", "Chromecast Audio"),
        ],
    ))
    .expect("send");
    let Some(BrowseEvent::Resolved(record)) = browser.poll_event() else {
        panic!("a resolved record");
    };
    assert!(browser.poll_event().is_none());
    let device = CastDevice::from_record(&record).expect("a device");
    assert_eq!(device.name.as_deref(), Some("Living Room"));
    assert_eq!(device.kind, DeviceKind::Single);
    assert_eq!(
        device.socket_addresses(),
        [SocketAddr::new(v4(10), 8009)],
        "the address and port from the records"
    );
    drop(send);
    assert!(browser.poll_event().is_none());
    assert!(browser.is_dead());

    // Another service type is not a Cast device.
    let other = ServiceInfo::new(
        "_http._tcp.local.",
        "x",
        "speaker.local.",
        &[v4(1)][..],
        80,
        None,
    )
    .expect("service");
    assert_eq!(
        browse_event(ServiceEvent::ServiceResolved(Box::new(
            other.as_resolved_service()
        ))),
        None
    );
}

// covers: C11
#[test]
fn instances_under_a_subtype_are_ignored() {
    let sub = record(
        "_3f2a8c41._sub._googlecast._tcp.local.",
        8009,
        &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"],
    );
    assert_eq!(CastDevice::from_record(&sub), Err(Skipped::Subtype));
    let device = record(
        "Speaker._googlecast._tcp.local.",
        8009,
        &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"],
    );
    assert!(CastDevice::from_record(&device).is_ok());
}

// covers: C12
#[test]
fn txt_strings_are_key_value_pairs_read_as_raw_bytes() {
    let txt = Txt::parse(&[
        b"id=abc".to_vec(),
        b"flag".to_vec(),
        b"fn=K\xc3\xbcche \\195".to_vec(),
        b"FN=second".to_vec(),
        b"empty=".to_vec(),
        b"zz=unknown".to_vec(),
    ]);
    assert_eq!(txt.get("id"), Some(&b"abc"[..]));
    assert_eq!(txt.get("flag"), None, "a string without = is skipped");
    assert_eq!(
        txt.text("fn").as_deref(),
        Some("K\u{fc}che \\195"),
        "UTF-8 as received; a backslash stays a backslash"
    );
    assert_eq!(txt.get("empty"), Some(&b""[..]));
    assert!(txt.keys().any(|key| key == "zz"), "unknown keys are kept");

    // Through the mDNS adapter the bytes arrive unescaped.
    let event = resolved(
        "Kitchen",
        8009,
        &[v4(11)],
        &[("id", ID), ("fn", "K\u{fc}che")],
    );
    let Some(BrowseEvent::Resolved(record)) = browse_event(event) else {
        panic!("resolved");
    };
    let device = CastDevice::from_record(&record).expect("device");
    assert_eq!(device.name.as_deref(), Some("K\u{fc}che"));
}

// covers: C13
#[test]
fn the_keys_the_sender_reads_and_an_id_that_must_be_a_uuid() {
    let full = record(
        "Speaker._googlecast._tcp.local.",
        8009,
        &[
            b"id=3F2A8C41-D27E-4B8F-9A06-C1D5E7F80B12",
            b"fn=Office",
            b"md=Chromecast",
            b"ve=05",
            b"ic=/setup/icon.png",
            b"ca=4100",
            b"rs=",
            b"st=0",
        ],
    );
    let device = CastDevice::from_record(&full).expect("device");
    assert_eq!(device.id, DeviceId::parse(ID).expect("id"));
    assert_eq!(device.id.to_string(), ID);
    assert_eq!(
        format!("{:?}", ListEvent::Added(DeviceKey::Id(device.id))),
        format!("Added(Id({ID}))")
    );
    assert_eq!(device.name.as_deref(), Some("Office"));
    assert_eq!(device.model.as_deref(), Some("Chromecast"));
    assert_eq!(device.version.as_deref(), Some("05"));
    assert_eq!(device.icon_path.as_deref(), Some("/setup/icon.png"));
    assert_eq!(device.other_keys, ["ca", "rs", "st"]);

    // `ca` changes nothing.
    let mut without_ca = full.clone();
    without_ca.txt.retain(|s| !s.starts_with(b"ca="));
    let mut other_ca = full.clone();
    other_ca.txt.push(b"ca=5".to_vec());
    other_ca.txt.retain(|s| s != b"ca=4100");
    for variant in [without_ca, other_ca] {
        let other = CastDevice::from_record(&variant).expect("device");
        assert_eq!(other.kind, device.kind);
        assert_eq!(other.socket_addresses(), device.socket_addresses());
    }

    // A missing model is not an error.
    let bare = record(
        "Bare._googlecast._tcp.local.",
        8009,
        &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"],
    );
    assert_eq!(CastDevice::from_record(&bare).expect("device").model, None);

    for bad in [
        &b"fn=No id"[..],
        b"id=",
        b"id=not-a-uuid",
        b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b1",
        b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12ff",
        b"id=3f2a8c41-d27e4b8f-9a06-c1d5e7f80b12",
        b"id=zf2a8c41d27e4b8f9a06c1d5e7f80b12",
    ] {
        let broken = record("Emulator._googlecast._tcp.local.", 8009, &[bad]);
        assert_eq!(
            CastDevice::from_record(&broken),
            Err(Skipped::BadId),
            "{}",
            String::from_utf8_lossy(bad)
        );
    }
}

// covers: C14
#[test]
fn a_port_other_than_8009_marks_a_group() {
    assert_eq!(DEVICE_PORT, 8009);
    let group = record(
        "Group._googlecast._tcp.local.",
        32187,
        &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12", b"fn=Downstairs"],
    );
    let device = CastDevice::from_record(&group).expect("listed");
    assert_eq!(device.kind, DeviceKind::Group);
    let mut list = DeviceList::new();
    assert!(matches!(
        list.apply(BrowseEvent::Resolved(group)),
        ListEvent::Added(_)
    ));
    assert_eq!(list.entries().len(), 1, "a group is listed");
}

// covers: C16
#[test]
fn one_id_on_several_interfaces_is_one_device_with_ipv4_first() {
    let v6 = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0x10));
    let mut list = DeviceList::new();
    let first = ServiceRecord {
        addresses: vec![v6, v4(20)],
        ..record(
            "A._googlecast._tcp.local.",
            8009,
            &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"],
        )
    };
    assert!(matches!(
        list.apply(BrowseEvent::Resolved(first)),
        ListEvent::Added(_)
    ));
    let key = DeviceKey::Id(DeviceId::parse(ID).expect("id"));
    let entry = list.get(key).expect("listed");
    assert_eq!(
        entry.addresses,
        [SocketAddr::new(v4(20), 8009), SocketAddr::new(v6, 8009)]
    );
    let second = ServiceRecord {
        addresses: vec![v4(21), v4(20), v6],
        ..record(
            "A._googlecast._tcp.local.",
            8009,
            &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"],
        )
    };
    list.remember_address(key, SocketAddr::new(v4(20), 8009));
    assert_eq!(
        list.apply(BrowseEvent::Resolved(second)),
        ListEvent::Updated(key)
    );
    assert_eq!(list.entries().len(), 1);
    let entry = list.get(key).expect("listed");
    assert_eq!(
        entry.addresses,
        [
            SocketAddr::new(v4(20), 8009),
            SocketAddr::new(v4(21), 8009),
            SocketAddr::new(v6, 8009)
        ],
        "the address that worked stays first"
    );
    list.remember_address(key, SocketAddr::new(v4(19), 8009));
    assert_eq!(
        list.get(key).expect("listed").addresses[0],
        SocketAddr::new(v4(20), 8009),
        "one its records no longer name is not tried again"
    );
    list.remember_address(key, SocketAddr::new(v4(21), 8009));

    // A link-local IPv6 address has no scope here, so it is never offered.
    let link_local = IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0x10));
    let scoped_away = ServiceRecord {
        addresses: vec![link_local, v4(22)],
        ..record(
            "B._googlecast._tcp.local.",
            8009,
            &[b"id=00000000000000000000000000000001"],
        )
    };
    let device = CastDevice::from_record(&scoped_away).expect("device");
    assert_eq!(device.addresses, [v4(22)]);
    assert_eq!(
        list.get(key).expect("listed").addresses[0],
        SocketAddr::new(v4(21), 8009)
    );
}

// covers: C17
#[test]
fn a_goodbye_during_a_session_keeps_the_device_listed_as_offline() {
    let mut list = DeviceList::new();
    let name = "A._googlecast._tcp.local.";
    let device = record(name, 8009, &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"]);
    list.apply(BrowseEvent::Resolved(device.clone()));
    let key = DeviceKey::Id(DeviceId::parse(ID).expect("id"));
    list.set_in_session(key, true);
    let goodbye = browse_event(ServiceEvent::ServiceRemoved(
        SERVICE_TYPE.to_owned(),
        name.to_owned(),
    ))
    .expect("a removal");
    assert_eq!(list.apply(goodbye.clone()), ListEvent::Offline(key));
    let entry = list.get(key).expect("still listed");
    assert!(!entry.online);
    list.set_in_session(key, false);
    assert!(list.get(key).is_none(), "gone once the session ends");

    list.apply(BrowseEvent::Resolved(device));
    assert_eq!(list.apply(goodbye), ListEvent::Removed(key));
    assert!(list.entries().is_empty());
}

// covers: C134
#[test]
fn a_goodbye_is_not_reported_while_the_device_answers_again() {
    let (send, receive) = mpsc::channel();
    let mut browser = MdnsBrowser::from_events(receive).with_local_nets(test_net());
    let device = || resolved("Chromecast-3f2a", 8009, &[v4(10)], &[("id", ID)]);
    send.send(device()).expect("send");
    let Some(BrowseEvent::Resolved(record)) = browser.poll_event() else {
        panic!("a resolved record");
    };
    send.send(ServiceEvent::ServiceRemoved(
        SERVICE_TYPE.to_owned(),
        record.fullname.clone(),
    ))
    .expect("send");
    assert_eq!(
        browser.poll_event(),
        None,
        "a goodbye alone removes nothing"
    );
    send.send(device()).expect("send");
    assert!(matches!(
        browser.poll_event(),
        Some(BrowseEvent::Resolved(_))
    ));
    assert_eq!(browser.poll_event(), None);
}

// covers: C134
#[test]
fn an_unanswered_goodbye_is_reported_after_the_wait_and_held_goodbyes_are_bounded() {
    let (send, receive) = mpsc::channel();
    let mut browser = MdnsBrowser::from_events(receive).with_local_nets(test_net());
    let goodbye =
        |name: &str| ServiceEvent::ServiceRemoved(SERVICE_TYPE.to_owned(), name.to_owned());
    let start = Instant::now();
    let fullname = format!("Chromecast-3f2a.{SERVICE_TYPE}");
    send.send(resolved("Chromecast-3f2a", 8009, &[v4(10)], &[("id", ID)]))
        .expect("send");
    assert!(matches!(
        browser.poll_event_at(start),
        Some(BrowseEvent::Resolved(_))
    ));
    for n in 0..MAX_DEVICES {
        send.send(goodbye(&format!("D{n}.{SERVICE_TYPE}")))
            .expect("send");
    }
    send.send(goodbye(&fullname)).expect("send");
    send.send(goodbye(&fullname)).expect("send");
    assert_eq!(
        browser.poll_event_at(start),
        None,
        "goodbyes for instances never resolved don't push the speaker's past the query"
    );
    let almost = start + CONFIRM_WAIT - Duration::from_millis(1);
    assert_eq!(browser.poll_event_at(almost), None);
    let due = start + CONFIRM_WAIT;
    assert_eq!(
        browser.poll_event_at(due),
        Some(BrowseEvent::Removed { fullname })
    );
    assert_eq!(browser.poll_event_at(due), None, "reported once");
    assert_eq!(
        browser.poll_event_at(due + CONFIRM_WAIT),
        None,
        "goodbyes for instances never resolved are dropped"
    );
}

// covers: C134
#[test]
fn instances_sharing_one_id_leave_room_to_hold_a_real_speakers_goodbye() {
    let (send, receive) = mpsc::channel();
    let mut browser = MdnsBrowser::from_events(receive).with_local_nets(test_net());
    let start = Instant::now();
    for n in 0..MAX_DEVICES {
        send.send(resolved(
            &format!("Fake-{n}"),
            8009,
            &[v4(20)],
            &[("id", ID)],
        ))
        .expect("send");
    }
    let real = "4f2a8c41d27e4b8f9a06c1d5e7f80b12";
    send.send(resolved("Kitchen", 8009, &[v4(11)], &[("id", real)]))
        .expect("send");
    while browser.poll_event_at(start).is_some() {}
    let fullname = format!("Kitchen.{SERVICE_TYPE}");
    send.send(ServiceEvent::ServiceRemoved(
        SERVICE_TYPE.to_owned(),
        fullname.clone(),
    ))
    .expect("send");
    assert_eq!(browser.poll_event_at(start), None);
    assert_eq!(
        browser.poll_event_at(start + CONFIRM_WAIT),
        Some(BrowseEvent::Removed { fullname })
    );
}

// A speaker that took another instance name, as after a name conflict, says
// goodbye under the old one only once both were announced.
// covers: C16, C116, C134
#[test]
fn a_device_under_a_new_instance_name_stays_when_the_old_name_goes() {
    for in_session in [false, true] {
        let (send, receive) = mpsc::channel();
        let mut browser = MdnsBrowser::from_events(receive).with_local_nets(test_net());
        let mut list = DeviceList::new();
        let key = DeviceKey::Id(DeviceId::parse(ID).expect("id"));
        let mut follow = |list: &mut DeviceList, at: Instant| {
            while let Some(event) = browser.poll_event_at(at) {
                list.apply(event);
            }
        };
        let start = Instant::now();
        let new_name = "Chromecast-3f2a (2)";
        for name in ["Chromecast-3f2a", new_name] {
            send.send(resolved(name, 8009, &[v4(10)], &[("id", ID)]))
                .expect("send");
        }
        follow(&mut list, start);
        list.set_in_session(key, in_session);
        let goodbye = |name: &str| {
            ServiceEvent::ServiceRemoved(SERVICE_TYPE.to_owned(), format!("{name}.{SERVICE_TYPE}"))
        };
        send.send(goodbye("Chromecast-3f2a")).expect("send");
        follow(&mut list, start);
        let due = start + CONFIRM_WAIT;
        follow(&mut list, due);
        let entry = list.get(key).expect("still listed");
        assert!(entry.online);
        assert_eq!(
            entry.device.as_ref().map(|device| device.instance.clone()),
            Some(format!("{new_name}.{SERVICE_TYPE}"))
        );

        list.set_in_session(key, false);
        send.send(goodbye(new_name)).expect("send");
        follow(&mut list, due);
        follow(&mut list, due + CONFIRM_WAIT);
        assert!(list.entries().is_empty(), "gone under its new name too");
    }
}

// Its old name is gone before the new one is announced, while it plays.
// covers: C16, C17, C116
#[test]
fn a_playing_device_back_under_a_new_instance_name_is_online_again() {
    let mut list = DeviceList::new();
    let key = DeviceKey::Id(DeviceId::parse(ID).expect("id"));
    let named = |name: &str| record(name, 8009, &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"]);
    let old = "A._googlecast._tcp.local.";
    let new = "A (2)._googlecast._tcp.local.";
    list.apply(BrowseEvent::Resolved(named(old)));
    list.set_in_session(key, true);
    list.apply(BrowseEvent::Removed {
        fullname: old.to_owned(),
    });
    assert_eq!(
        list.apply(BrowseEvent::Resolved(named(new))),
        ListEvent::Updated(key)
    );
    assert!(list.get(key).expect("listed").online);
    list.set_in_session(key, false);
    assert!(list.get(key).is_some(), "it stays when the session ends");
}

// Refresh Devices asks for every device again: one that went without a
// goodbye never answers, one that did not go does.
// covers: C134
#[test]
fn a_device_that_does_not_answer_a_fresh_browse_is_reported_gone_after_ten_seconds() {
    let (send, receive) = mpsc::channel();
    let mut browser = MdnsBrowser::from_events(receive).with_local_nets(test_net());
    let den = "4f2a8c41d27e4b8f9a06c1d5e7f80b12";
    let start = Instant::now();
    let kitchen = resolved("Kitchen", 8009, &[v4(10)], &[("id", ID)]);
    send.send(kitchen).expect("send");
    let den = || resolved("Den", 8009, &[v4(11)], &[("id", den)]);
    send.send(den()).expect("send");
    while browser.poll_event_at(start).is_some() {}

    browser.browse_again();
    assert_eq!(browser.poll_event_at(start), None);
    send.send(den()).expect("send");
    let almost = start + CONFIRM_WAIT - Duration::from_millis(1);
    assert!(matches!(
        browser.poll_event_at(almost),
        Some(BrowseEvent::Resolved(_))
    ));
    assert_eq!(browser.poll_event_at(almost), None, "ten seconds to answer");
    let due = start + CONFIRM_WAIT;
    assert_eq!(
        browser.poll_event_at(due),
        Some(BrowseEvent::Removed {
            fullname: format!("Kitchen.{SERVICE_TYPE}")
        })
    );
    assert_eq!(browser.poll_event_at(due), None);
}

// It is on, though nothing plays on it: it leaves once it is off. Its own
// goodbye still counts at once.
// covers: C134
#[test]
fn a_device_that_is_on_stays_after_a_fresh_browse_it_does_not_answer() {
    let id = DeviceId::parse(ID).expect("id");
    let fullname = format!("Kitchen.{SERVICE_TYPE}");
    let gone = Some(BrowseEvent::Removed {
        fullname: fullname.clone(),
    });
    let start = Instant::now();
    let refreshed = || {
        let (send, receive) = mpsc::channel();
        let mut browser = MdnsBrowser::from_events(receive).with_local_nets(test_net());
        let kitchen = resolved("Kitchen", 8009, &[v4(10)], &[("id", ID)]);
        send.send(kitchen).expect("send");
        while browser.poll_event_at(start).is_some() {}
        browser.keep_listed(Some(id));
        browser.browse_again();
        assert_eq!(browser.poll_event_at(start), None);
        (send, browser)
    };
    let later = start + Duration::from_secs(60);
    let (_send, mut browser) = refreshed();
    assert_eq!(browser.poll_event_at(later), None, "it is on");
    browser.keep_listed(None);
    assert_eq!(browser.poll_event_at(later), gone);

    let (send, mut browser) = refreshed();
    let goodbye = ServiceEvent::ServiceRemoved(SERVICE_TYPE.to_owned(), fullname);
    send.send(goodbye).expect("send");
    assert_eq!(browser.poll_event_at(start), None);
    assert_eq!(browser.poll_event_at(start + CONFIRM_WAIT), gone);
}

// covers: C134
#[test]
fn a_held_goodbye_is_reported_after_thirty_seconds_even_while_a_flood_holds_the_query() {
    let (send, receive) = mpsc::channel();
    let mut browser = MdnsBrowser::from_events(receive).with_local_nets(test_net());
    let start = Instant::now();
    let fullname = format!("Chromecast-3f2a.{SERVICE_TYPE}");
    let other = "4f2a8c41d27e4b8f9a06c1d5e7f80b12";
    let flood = || resolved("Kitchen", 8009, &[v4(11)], &[("id", other)]);
    send.send(resolved("Chromecast-3f2a", 8009, &[v4(10)], &[("id", ID)]))
        .expect("send");
    assert!(browser.poll_event_at(start).is_some());
    send.send(ServiceEvent::ServiceRemoved(
        SERVICE_TYPE.to_owned(),
        fullname.clone(),
    ))
    .expect("send");
    send.send(flood()).expect("send");
    let limit = start + Duration::from_secs(30);
    for at in [start, limit - Duration::from_millis(1)] {
        send.send(flood()).expect("send");
        assert!(matches!(
            browser.poll_event_at(at),
            Some(BrowseEvent::Resolved(_))
        ));
    }
    send.send(flood()).expect("send");
    assert_eq!(
        browser.poll_event_at(limit),
        Some(BrowseEvent::Removed { fullname })
    );
}

// covers: C134
#[test]
fn a_goodbye_waits_ten_seconds_from_the_query_that_went_out_for_it() {
    let (send, receive) = mpsc::channel();
    let mut browser = MdnsBrowser::from_events(receive).with_local_nets(test_net());
    let start = Instant::now();
    let fullname = format!("Chromecast-3f2a.{SERVICE_TYPE}");
    send.send(resolved("Chromecast-3f2a", 8009, &[v4(10)], &[("id", ID)]))
        .expect("send");
    assert!(browser.poll_event_at(start).is_some());
    send.send(ServiceEvent::ServiceRemoved(
        SERVICE_TYPE.to_owned(),
        fullname.clone(),
    ))
    .expect("send");
    let other = "4f2a8c41d27e4b8f9a06c1d5e7f80b12";
    send.send(resolved("Kitchen", 8009, &[v4(11)], &[("id", other)]))
        .expect("send");
    assert!(
        matches!(browser.poll_event_at(start), Some(BrowseEvent::Resolved(_))),
        "the query waits while events are queued"
    );
    let late = start + CONFIRM_WAIT + Duration::from_secs(5);
    assert_eq!(browser.poll_event_at(late), None, "the query goes out now");
    let sent = late + CONFIRM_WAIT;
    assert_eq!(browser.poll_event_at(sent - Duration::from_millis(1)), None);
    assert_eq!(
        browser.poll_event_at(sent),
        Some(BrowseEvent::Removed { fullname })
    );
}

// covers: C135
#[test]
fn a_record_at_loopback_multicast_or_an_off_link_public_address_lists_nothing() {
    let (send, receive) = mpsc::channel();
    let mut browser = MdnsBrowser::from_events(receive);
    for address in [
        IpAddr::from([127, 0, 0, 1]),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::from([224, 0, 0, 251]),
        IpAddr::from([203, 0, 113, 7]),
    ] {
        send.send(resolved("Chromecast-3f2a", 8009, &[address], &[("id", ID)]))
            .expect("send");
        assert_eq!(browser.poll_event(), None, "{address}");
    }
}

// covers: C135
#[test]
fn only_addresses_on_our_links_or_private_routed_ones_are_kept() {
    let v6 = |segments: [u16; 8]| IpAddr::V6(Ipv6Addr::from(segments));
    let own = IpAddr::from([192, 168, 1, 20]);
    let net = |address, prefix| LocalNet { address, prefix };
    let nets = [
        net(own, 24),
        net(v6([0xfe80, 0, 0, 0, 0, 0, 0, 1]), 64),
        net(v6([0x2001, 0xdb8, 0, 0, 0, 0, 0, 5]), 64),
        net(v6([0x2001, 0, 0xabcd, 0, 0, 0, 0, 1]), 32),
    ];
    for address in [
        IpAddr::from([192, 168, 1, 30]),
        IpAddr::from([10, 9, 8, 7]),
        v6([0xfd00, 0, 0, 0, 0, 0, 0, 5]),
        v6([0x2001, 0xdb8, 0, 0, 0, 0, 0, 9]),
        v6([0xfe80, 0, 0, 0, 0, 0, 0, 9]),
    ] {
        assert!(on_local_link(address, &nets), "{address} is kept");
    }
    for address in [
        IpAddr::from([127, 0, 0, 1]),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::from([0, 0, 0, 0]),
        IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        IpAddr::from([224, 0, 0, 251]),
        v6([0xff02, 0, 0, 0, 0, 0, 0, 0xfb]),
        IpAddr::from([255, 255, 255, 255]),
        IpAddr::from([192, 168, 1, 255]),
        own,
        IpAddr::V6(Ipv4Addr::from([192, 168, 1, 20]).to_ipv6_mapped()),
        IpAddr::from([203, 0, 113, 7]),
        v6([0x2001, 0, 0xabcd, 0, 0, 0, 0, 9]),
        v6([0x2002, 0xcb00, 0x7107, 0, 0, 0, 0, 1]),
        IpAddr::from([169, 254, 3, 4]),
    ] {
        assert!(!on_local_link(address, &nets), "{address} is dropped");
    }
    let link_local_v4 = [net(IpAddr::from([169, 254, 1, 1]), 16)];
    assert!(on_local_link(
        IpAddr::from([169, 254, 3, 4]),
        &link_local_v4
    ));

    let (send, receive) = mpsc::channel();
    let mut browser = MdnsBrowser::from_events(receive).with_local_nets(nets.to_vec());
    let kept = IpAddr::from([192, 168, 1, 30]);
    let mixed = [IpAddr::from([127, 0, 0, 1]), kept];
    send.send(resolved("Chromecast-3f2a", 8009, &mixed, &[("id", ID)]))
        .expect("send");
    let Some(BrowseEvent::Resolved(record)) = browser.poll_event() else {
        panic!("a resolved record");
    };
    assert_eq!(record.addresses, [kept]);
}

// covers: C17, C81, C90
#[test]
fn only_a_device_found_back_or_at_other_addresses_is_announced() {
    let mut list = DeviceList::new();
    let mut announcements = Announcements::default();
    let id = DeviceId::parse(ID).expect("id");
    let name = "A._googlecast._tcp.local.";
    let mut device = record(name, 8009, &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"]);
    let mut apply = |list: &mut DeviceList, event| {
        let change = list.apply(event);
        announcements.note(list, &change)
    };
    assert_eq!(
        apply(&mut list, BrowseEvent::Resolved(device.clone())),
        Some(id)
    );
    assert_eq!(
        apply(&mut list, BrowseEvent::Resolved(device.clone())),
        None
    );
    device.txt.push(b"st=1".to_vec());
    assert_eq!(
        apply(&mut list, BrowseEvent::Resolved(device.clone())),
        None,
        "a TXT change"
    );

    list.set_in_session(DeviceKey::Id(id), true);
    let goodbye = BrowseEvent::Removed {
        fullname: name.to_owned(),
    };
    assert_eq!(apply(&mut list, goodbye), None);
    assert_eq!(
        apply(&mut list, BrowseEvent::Resolved(device.clone())),
        Some(id),
        "back"
    );
    device.addresses = vec![v4(11)];
    assert_eq!(
        apply(&mut list, BrowseEvent::Resolved(device)),
        Some(id),
        "other addresses"
    );
}

fn numbered(n: u32) -> (DeviceKey, BrowseEvent) {
    let id = format!("{n:032x}");
    let key = DeviceKey::Id(DeviceId::parse(&id).expect("id"));
    let record = ServiceRecord {
        fullname: format!("D{n}._googlecast._tcp.local."),
        port: DEVICE_PORT,
        txt: vec![format!("id={id}").into_bytes()],
        addresses: vec![v4(10)],
    };
    (key, BrowseEvent::Resolved(record))
}

// covers: C108
#[test]
fn a_flood_of_devices_never_displaces_a_listed_device() {
    let mut list = DeviceList::new();
    let manual = SocketAddr::from(([192, 0, 2, 200], DEVICE_PORT));
    list.add_manual(manual);
    let (playing, event) = numbered(1);
    list.apply(event);
    list.set_in_session(playing, true);
    let last = 10_002;
    for n in 2..=last {
        let (key, event) = numbered(n);
        let change = list.apply(event);
        if (n as usize) < MAX_DEVICES {
            assert_eq!(change, ListEvent::Added(key));
        } else {
            assert_eq!(change, ListEvent::Skipped(Skipped::ListFull), "device {n}");
        }
    }
    assert_eq!(list.entries().len(), MAX_DEVICES);
    for key in [playing, DeviceKey::Manual(manual), numbered(2).0] {
        assert!(list.get(key).is_some(), "{key:?} stays listed");
    }
    assert!(list.get(numbered(last).0).is_none(), "a new one is ignored");
    let (listed, mut again) = numbered(2);
    if let BrowseEvent::Resolved(record) = &mut again {
        record.addresses = vec![v4(11)];
    }
    assert_eq!(
        list.apply(again),
        ListEvent::Updated(listed),
        "a listed device still updates"
    );
}

// covers: C18
#[test]
fn a_manual_address_works_without_txt_until_a_browse_finds_its_id() {
    let mut list = DeviceList::new();
    let address = SocketAddr::new(v4(10), 8009);
    assert_eq!(
        list.add_manual(address),
        ListEvent::Added(DeviceKey::Manual(address))
    );
    let entry = list.get(DeviceKey::Manual(address)).expect("listed");
    assert_eq!(entry.device, None);
    assert_eq!(entry.addresses, [address]);
    let found = record(
        "A._googlecast._tcp.local.",
        8009,
        &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"],
    );
    let id = DeviceId::parse(ID).expect("id");
    assert_eq!(
        list.apply(BrowseEvent::Resolved(found)),
        ListEvent::Identified { from: address, id }
    );
    assert!(list.get(DeviceKey::Manual(address)).is_none());
    assert_eq!(list.entries().len(), 1);
    assert!(list.get(DeviceKey::Id(id)).is_some());
    assert_eq!(list.remove_manual(address), None, "found, it stays");
    assert_eq!(list.entries().len(), 1);
}

// covers: C18
// No record vouches for a device added by address, so it is listed
// offline until a check reaches it.
#[test]
fn a_manual_address_is_listed_offline_until_a_check_reaches_it() {
    let mut list = DeviceList::new();
    let address = SocketAddr::new(v4(10), 8009);
    list.add_manual(address);
    let entry = list.get(DeviceKey::Manual(address)).expect("listed");
    assert!(!entry.online, "nothing has reached it yet");

    let key = DeviceKey::Manual(address);
    assert_eq!(
        list.set_reachable(address, true),
        Some(ListEvent::Updated(key))
    );
    assert!(list.get(key).expect("listed").online);
    assert_eq!(list.set_reachable(address, true), None, "no change");
    assert_eq!(
        list.set_reachable(address, false),
        Some(ListEvent::Updated(key))
    );
    assert!(!list.get(key).expect("listed").online);
    let other = SocketAddr::new(v4(11), 8009);
    assert_eq!(list.set_reachable(other, true), None, "not listed");
}

// covers: C17, C18
// A session's own health decides while it runs, and a device added by
// address stays listed when its session ends.
#[test]
fn a_session_holds_the_reachability_of_a_manual_address() {
    let mut list = DeviceList::new();
    let address = SocketAddr::new(v4(10), 8009);
    let key = DeviceKey::Manual(address);
    list.add_manual(address);
    list.set_in_session(key, true);
    assert_eq!(list.set_reachable(address, true), None);
    list.set_in_session(key, false);
    let entry = list.get(key).expect("still listed");
    assert!(!entry.online);
}

/// Polls `reach` until a check changed `list`, for checks that answer on
/// their own threads.
fn poll_until_changed(reach: &mut Reachability, list: &mut DeviceList) -> Vec<ListEvent> {
    for _ in 0..400 {
        let events = reach.poll(list, Instant::now());
        if !events.is_empty() {
            return events;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("no check changed the list");
}

static STALE_PROBES: AtomicUsize = AtomicUsize::new(0);
static STALE_ANSWER: AtomicBool = AtomicBool::new(true);

// covers: C18
#[test]
fn an_address_reached_before_a_relaunch_leads_unless_a_host_name_was_typed() {
    let at = |last: u8| SocketAddr::new(v4(last), 8009);
    let id = DeviceId([0xA1; 16]);
    for named_first in [None, Some(false), Some(true)] {
        let mut list = DeviceList::new();
        list.found_as(at(10), id);
        list.add_manual(at(10));
        let name = |list: &mut DeviceList| {
            list.set_host_name(at(10), "speaker.local", |_, port| {
                Ok(SocketAddr::new(v4(10), port))
            });
        };
        if named_first == Some(true) {
            name(&mut list);
        }
        list.reached_before(at(10), Some(at(41)));
        if named_first == Some(false) {
            name(&mut list);
        }
        let entry = list.get(DeviceKey::Manual(at(10))).expect("listed");
        if named_first.is_none() {
            assert_eq!(entry.addresses, [at(41), at(10)]);
        } else {
            assert_eq!(entry.addresses, [at(10)], "{named_first:?}");
        }
    }
}

// covers: C18
#[test]
fn a_typed_host_name_is_looked_up_again_by_every_check() {
    let at = |last: u8| SocketAddr::new(v4(last), 8009);
    let mut list = DeviceList::new();
    list.add_manual(at(10));
    list.set_host_name(at(10), "speaker.local", |_, port| {
        Ok(SocketAddr::new(v4(11), port))
    });
    let mut reach = Reachability::new(|address| address == SocketAddr::new(v4(11), 8009));
    let typed = DeviceKey::Manual(at(10));
    assert_eq!(
        poll_until_changed(&mut reach, &mut list),
        [ListEvent::Updated(typed)]
    );
    let entry = list.get(typed).expect("keeps its key");
    assert!(entry.online);
    assert_eq!(entry.addresses, [at(11)]);

    let named = |last: u8, name: &str| {
        BrowseEvent::Resolved(ServiceRecord {
            addresses: vec![v4(last)],
            ..record(
                &format!("{name}._googlecast._tcp.local."),
                8009,
                &[format!("id=0000000000000000000000000000000{name}").as_bytes()],
            )
        })
    };
    assert!(
        matches!(list.apply(named(10, "b")), ListEvent::Added(_)),
        "another device has its old address"
    );
    assert!(matches!(
        list.apply(named(11, "a")),
        ListEvent::Identified { from, .. } if from == at(10)
    ));
    assert_eq!(list.entries().len(), 2);
}

// covers: C17, C18
// A check that started before a session opened and ended says nothing
// about the device now; it is dropped, and a fresh one runs at once.
#[test]
fn a_check_older_than_the_last_session_is_dropped_and_run_again() {
    fn answers(_: SocketAddr) -> bool {
        let reached = STALE_ANSWER.load(Ordering::SeqCst);
        STALE_PROBES.fetch_add(1, Ordering::SeqCst);
        reached
    }
    let mut list = DeviceList::new();
    let address = SocketAddr::new(v4(10), 8009);
    let key = DeviceKey::Manual(address);
    list.add_manual(address);
    let mut reach = Reachability::new(answers);
    let now = Instant::now();
    assert!(reach.poll(&mut list, now).is_empty());
    for _ in 0..400 {
        if STALE_PROBES.load(Ordering::SeqCst) == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        STALE_PROBES.load(Ordering::SeqCst),
        1,
        "the first check ran"
    );

    // A short session to a dead device opens and ends while that check
    // reports a device that answered.
    list.set_in_session(key, true);
    list.set_in_session(key, false);
    STALE_ANSWER.store(false, Ordering::SeqCst);
    for _ in 0..400 {
        reach.poll(&mut list, now);
        assert!(
            !list.get(key).expect("listed").online,
            "the stale answer is dropped"
        );
        if STALE_PROBES.load(Ordering::SeqCst) == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        STALE_PROBES.load(Ordering::SeqCst),
        2,
        "checked again at once, not after the interval"
    );
    for _ in 0..20 {
        reach.poll(&mut list, now);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!list.get(key).expect("listed").online);
}

// covers: C18, C90
#[test]
fn a_group_added_by_address_is_checked_where_it_last_worked_too() {
    fn answers(address: SocketAddr) -> bool {
        address.port() == 32_190
    }
    let mut list = DeviceList::new();
    let typed = SocketAddr::new(v4(10), 32_187);
    let txt: [&[u8]; 1] = [b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"];
    let id = DeviceId::parse(ID).expect("id");
    list.add_manual(typed);
    list.apply(BrowseEvent::Resolved(record(
        "A._googlecast._tcp.local.",
        32_187,
        &txt,
    )));
    list.remember_address(DeviceKey::Id(id), SocketAddr::new(v4(11), 32_190));
    list.apply(BrowseEvent::Removed {
        fullname: "A._googlecast._tcp.local.".to_owned(),
    });
    list.add_manual(typed);
    let mut reach = Reachability::new(answers);
    assert_eq!(
        poll_until_changed(&mut reach, &mut list),
        [ListEvent::Updated(DeviceKey::Manual(typed))]
    );
    assert!(list.get(DeviceKey::Manual(typed)).expect("listed").online);
}

static PROBES: AtomicUsize = AtomicUsize::new(0);

// covers: C18
// A device added by address is checked at once and again on the
// interval, and goes offline when a check fails.
#[test]
fn a_manual_address_is_checked_at_once_and_again_on_the_interval() {
    fn answers(address: SocketAddr) -> bool {
        PROBES.fetch_add(1, Ordering::SeqCst);
        address.port() == 8009
    }
    let mut list = DeviceList::new();
    let on = SocketAddr::new(v4(10), 8009);
    let off = SocketAddr::new(v4(12), 8010);
    list.add_manual(on);
    list.add_manual(off);
    let mut reach = Reachability::new(answers);
    assert_eq!(
        poll_until_changed(&mut reach, &mut list),
        [ListEvent::Updated(DeviceKey::Manual(on))]
    );
    assert!(list.get(DeviceKey::Manual(on)).expect("listed").online);
    assert!(!list.get(DeviceKey::Manual(off)).expect("listed").online);
    for _ in 0..40 {
        reach.poll(&mut list, Instant::now());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        PROBES.load(Ordering::SeqCst),
        2,
        "nothing more before the interval"
    );

    let later = Instant::now() + CHECK_INTERVAL + Duration::from_secs(1);
    reach.poll(&mut list, later);
    for _ in 0..400 {
        if PROBES.load(Ordering::SeqCst) == 4 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(PROBES.load(Ordering::SeqCst), 4, "both checked again");

    // The device stops answering.
    fn silent(_: SocketAddr) -> bool {
        false
    }
    let mut reach = Reachability::new(silent);
    assert_eq!(
        poll_until_changed(&mut reach, &mut list),
        [ListEvent::Updated(DeviceKey::Manual(on))]
    );
    assert!(!list.get(DeviceKey::Manual(on)).expect("listed").online);
}

// covers: C18
// A check whose probe panics (a bug) counts as one that did not reach the
// device, instead of leaving the address checked forever.
#[test]
fn a_check_that_panics_reports_the_device_unreached() {
    fn panics(_: SocketAddr) -> bool {
        panic!("a bug in a check (test)");
    }
    let mut list = DeviceList::new();
    let address = SocketAddr::new(v4(13), 8009);
    let key = DeviceKey::Manual(address);
    list.add_manual(address);
    list.set_reachable(address, true);
    let mut reach = Reachability::new(panics);
    assert_eq!(
        poll_until_changed(&mut reach, &mut list),
        [ListEvent::Updated(key)]
    );
    assert!(!list.get(key).expect("listed").online);
}

// A proxy or filter on the path may take the TCP connect with no device
// behind it (a Mac reached 192.0.2.1 that way, 2026-10-28).
// covers: C18
#[test]
fn the_live_check_reaches_a_device_that_completes_the_tls_handshake_only() {
    let device = FakeDevice::start(Behavior::default());
    assert!(connects(device.address));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a loopback port");
    let silent = listener.local_addr().expect("its address");
    assert!(!connects(silent), "a TCP accept alone is no answer");
    let closed = {
        let spare = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a loopback port");
        spare.local_addr().expect("its address")
    };
    assert!(!connects(closed));
}

// covers: C18
#[test]
fn a_manual_address_no_browse_found_can_be_taken_back() {
    let mut list = DeviceList::new();
    let address = SocketAddr::new(v4(10), 8009);
    list.add_manual(address);
    assert_eq!(
        list.add_manual(address),
        ListEvent::Updated(DeviceKey::Manual(address)),
        "listed once"
    );
    assert_eq!(
        list.remove_manual(address),
        Some(ListEvent::Removed(DeviceKey::Manual(address)))
    );
    assert!(list.entries().is_empty());
    assert_eq!(list.remove_manual(address), None);
}

// covers: C16, C18
#[test]
fn adding_the_address_of_a_listed_device_names_that_device() {
    let mut list = DeviceList::new();
    let found = record(
        "A._googlecast._tcp.local.",
        8009,
        &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"],
    );
    list.apply(BrowseEvent::Resolved(found));
    let id = DeviceId::parse(ID).expect("id");
    let address = SocketAddr::new(v4(10), 8009);
    assert_eq!(
        list.add_manual(address),
        ListEvent::Updated(DeviceKey::Id(id)),
        "the listed device, not a second row"
    );
    assert_eq!(list.entries().len(), 1);
    let other_port = SocketAddr::new(v4(10), 8010);
    assert_eq!(
        list.add_manual(other_port),
        ListEvent::Added(DeviceKey::Manual(other_port)),
        "another port is another device"
    );
}

// Partly C16 and C18: a manual address that a found device already has
// stays that device's one row.
// covers: C16
#[test]
fn a_manual_address_of_a_listed_device_names_that_device() {
    let mut list = DeviceList::new();
    let found = record(
        "A._googlecast._tcp.local.",
        8009,
        &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"],
    );
    list.apply(BrowseEvent::Resolved(found));
    let id = DeviceId::parse(ID).expect("id");
    let address = SocketAddr::new(v4(10), 8009);
    assert_eq!(
        list.add_manual(address),
        ListEvent::Updated(DeviceKey::Id(id))
    );
    assert_eq!(list.entries().len(), 1);
    assert!(list.get(DeviceKey::Manual(address)).is_none());

    let other = SocketAddr::new(v4(10), 8010);
    assert_eq!(
        list.add_manual(other),
        ListEvent::Added(DeviceKey::Manual(other))
    );
    assert_eq!(list.entries().len(), 2);
}

// Attacks A and B of the 2026-11-04 security review: a record from another
// instance names a listed device's `id` with an address of its own.
// covers: C116
#[test]
fn a_record_from_another_instance_never_moves_a_listed_device() {
    let mut list = DeviceList::new();
    let key = DeviceKey::Id(DeviceId::parse(ID).expect("id"));
    let own = record(
        "A._googlecast._tcp.local.",
        8009,
        &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"],
    );
    list.apply(BrowseEvent::Resolved(own));
    for addresses in [vec![v4(66)], vec![v4(10), v4(66)]] {
        let posing = ServiceRecord {
            addresses,
            ..record(
                "Kitchen._googlecast._tcp.local.",
                8009,
                &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"],
            )
        };
        list.apply(BrowseEvent::Resolved(posing));
        let entry = list.get(key).expect("listed");
        assert_eq!(entry.addresses, [SocketAddr::new(v4(10), 8009)]);
        assert_eq!(
            entry.device.as_ref().map(|device| device.instance.as_str()),
            Some("A._googlecast._tcp.local.")
        );
    }
    assert_eq!(list.entries().len(), 1);

    let moved = ServiceRecord {
        addresses: vec![v4(11)],
        ..record(
            "a._googlecast._tcp.local.",
            8009,
            &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"],
        )
    };
    assert_eq!(
        list.apply(BrowseEvent::Resolved(moved)),
        ListEvent::Updated(key)
    );
    assert_eq!(
        list.get(key).expect("listed").addresses,
        [SocketAddr::new(v4(11), 8009)],
        "its own instance moves it"
    );
}

// covers: C18, C116
#[test]
fn a_device_added_by_address_is_where_its_records_say_then_where_it_worked_then_where_typed() {
    let at = |last: u8| SocketAddr::new(v4(last), 8009);
    let moved = |addresses: Vec<IpAddr>| {
        BrowseEvent::Resolved(ServiceRecord {
            addresses,
            ..record(
                "A._googlecast._tcp.local.",
                8009,
                &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"],
            )
        })
    };
    let key = DeviceKey::Id(DeviceId::parse(ID).expect("id"));
    let mut list = DeviceList::new();
    list.add_manual(at(10));
    list.apply(moved(vec![v4(9), v4(10)]));
    assert_eq!(list.entries()[0].addresses, [at(10)], "it has not moved");
    list.apply(moved(vec![v4(11), v4(13)]));
    assert_eq!(list.entries()[0].addresses, [at(11), at(13), at(10)]);
    list.remember_address(key, at(11));
    assert_eq!(list.entries()[0].addresses, [at(11), at(10)]);
    list.apply(moved(vec![v4(12)]));
    list.remember_address(key, at(11));
    assert_eq!(list.entries()[0].addresses, [at(12), at(11), at(10)]);

    assert_eq!(
        list.add_manual(at(10)),
        ListEvent::Updated(key),
        "the typed address still names it"
    );
    assert_eq!(list.entries().len(), 1);

    list.set_in_session(key, true);
    list.apply(BrowseEvent::Removed {
        fullname: "A._googlecast._tcp.local.".to_owned(),
    });
    assert_eq!(list.entries()[0].addresses, [at(11), at(10)]);
}

// Both typed addresses are old by the time the speaker moves once more.
// covers: C16, C18
#[test]
fn a_device_typed_at_two_addresses_stays_one_row_when_it_moves_again() {
    let at = |last: u8| SocketAddr::new(v4(last), 8009);
    let moved = |last: u8| {
        BrowseEvent::Resolved(ServiceRecord {
            addresses: vec![v4(last)],
            ..record(
                "A._googlecast._tcp.local.",
                8009,
                &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"],
            )
        })
    };
    let mut list = DeviceList::new();
    list.add_manual(at(10));
    list.apply(moved(10));
    list.add_manual(at(11));
    for last in [11, 12] {
        list.apply(moved(last));
        list.add_manual(at(10));
        list.add_manual(at(11));
        assert_eq!(list.entries().len(), 1, "at {last}");
        assert_eq!(list.entries()[0].addresses[0], at(last));
    }
    list.remove_manual(at(10));
    list.remove_manual(at(11));
    assert_eq!(list.entries()[0].addresses, [at(12)]);
}

// The user takes back the address of a speaker that has moved to another
// one since: from then on its own records say where it is.
// covers: C15, C18, C116
#[test]
fn a_device_whose_typed_address_was_taken_back_follows_its_records() {
    let mut list = DeviceList::new();
    let typed = SocketAddr::new(v4(10), 8009);
    list.add_manual(typed);
    let found = record(
        "A._googlecast._tcp.local.",
        8009,
        &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"],
    );
    list.apply(BrowseEvent::Resolved(found.clone()));
    let moved = ServiceRecord {
        addresses: vec![v4(11)],
        ..found
    };
    list.apply(BrowseEvent::Resolved(moved.clone()));

    list.remove_manual(typed);
    list.apply(BrowseEvent::Resolved(moved));
    assert_eq!(list.entries().len(), 1);
    assert_eq!(list.entries()[0].addresses, [SocketAddr::new(v4(11), 8009)]);
}

// A listed speaker got a new address and the user adds that one before its
// records say so: once they do, it is one row again.
// covers: C16, C18, C116
#[test]
fn a_listed_device_added_again_at_its_new_address_stays_one_row() {
    let mut list = DeviceList::new();
    let found = record(
        "A._googlecast._tcp.local.",
        8009,
        &[b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12"],
    );
    list.apply(BrowseEvent::Resolved(found.clone()));
    let new_address = SocketAddr::new(v4(11), 8009);
    list.add_manual(new_address);

    let moved = ServiceRecord {
        addresses: vec![v4(11)],
        ..found
    };
    list.apply(BrowseEvent::Resolved(moved));
    let keys: Vec<DeviceKey> = list.entries().iter().map(|entry| entry.key).collect();
    let id = DeviceId::parse(ID).expect("id");
    assert_eq!(keys, [DeviceKey::Id(id)]);
    assert_eq!(list.entries()[0].addresses, [new_address]);
}

const DEN: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";

/// The records of the speaker `name`, device `id`, at the address ending
/// in `last`.
fn announced(name: &str, id: &str, last: u8) -> BrowseEvent {
    BrowseEvent::Resolved(ServiceRecord {
        addresses: vec![v4(last)],
        ..record(
            &format!("{name}._googlecast._tcp.local."),
            8009,
            &[format!("id={id}").as_bytes()],
        )
    })
}

// The router hands out new addresses: Kitchen goes from .20 to .21 and Den
// gets .20. Kitchen loses power, and its music never plays in Den.
// covers: C18, C111
#[test]
fn a_speaker_is_never_tried_where_another_ones_records_say_it_is() {
    let at = |last: u8| SocketAddr::new(v4(last), 8009);
    let kitchen = DeviceKey::Id(DeviceId::parse(ID).expect("id"));
    let den = DeviceKey::Id(DeviceId::parse(DEN).expect("id"));
    for typed in [true, false] {
        let mut list = DeviceList::new();
        if typed {
            list.add_manual(at(20));
        }
        list.apply(announced("Kitchen", ID, 20));
        let records = GroupRecords::new(vec![at(20)]);
        list.set_in_session(kitchen, true);
        records.set_reached(at(20));
        let tried = |list: &mut DeviceList| {
            list.follow(kitchen, &records);
            records.get().group
        };
        assert_eq!(tried(&mut list), [at(20)]);

        list.apply(announced("Den", DEN, 20));
        assert_eq!(tried(&mut list), [], "typed: {typed}, before its own news");
        list.apply(announced("Kitchen", ID, 21));
        assert_eq!(tried(&mut list), [at(21)], "typed: {typed}");
        list.apply(BrowseEvent::Removed {
            fullname: "Kitchen._googlecast._tcp.local.".to_owned(),
        });
        assert_eq!(tried(&mut list), [at(21)], "typed: {typed}, no power");
        assert_eq!(list.get(den).expect("listed").addresses, [at(20)]);
    }
}

// Kitchen was added as a name, which is at .20 now. A browse lists it before
// the name is looked up, at .10, which Den has by then.
// covers: C18
#[test]
fn a_speaker_a_browse_lists_before_its_name_is_looked_up_is_tried_where_typed() {
    let at = |last: u8| SocketAddr::new(v4(last), 8009);
    let id = DeviceId::parse(ID).expect("id");
    let kitchen = DeviceKey::Id(id);
    for (den_has_it, tried) in [(false, vec![at(10), at(20)]), (true, vec![at(20)])] {
        let mut list = DeviceList::new();
        list.apply(announced("Kitchen", ID, 10));
        if den_has_it {
            list.apply(announced("Den", DEN, 10));
        }
        list.found_as(at(20), id);
        assert_eq!(list.add_manual(at(20)), ListEvent::Updated(kitchen));
        assert_eq!(list.get(kitchen).expect("listed").addresses, tried);
    }
}

// Kitchen, typed at .20, is off and out of the browse when Den gets .20.
// covers: C16, C18
#[test]
fn a_typed_address_stays_its_speakers_when_another_one_gets_it() {
    let at = |last: u8| SocketAddr::new(v4(last), 8009);
    let typed = DeviceKey::Manual(at(20));
    let den = DeviceKey::Id(DeviceId::parse(DEN).expect("id"));
    let mut list = DeviceList::new();
    list.add_manual(at(20));
    list.apply(announced("Kitchen", ID, 20));
    list.apply(BrowseEvent::Removed {
        fullname: "Kitchen._googlecast._tcp.local.".to_owned(),
    });
    assert_eq!(list.add_manual(at(20)), ListEvent::Added(typed));
    assert_eq!(list.get(typed).expect("listed").addresses, [at(20)]);

    for _ in 0..2 {
        let change = list.apply(announced("Den", DEN, 20));
        assert!(
            matches!(change, ListEvent::Added(key) | ListEvent::Updated(key) if key == den),
            "{change:?}"
        );
        assert_eq!(list.add_manual(at(20)), ListEvent::Updated(typed));
        assert_eq!(list.get(typed).expect("listed").addresses, []);
    }
    list.apply(announced("Den", DEN, 22));
    assert_eq!(list.get(typed).expect("listed").addresses, [at(20)]);

    let id = DeviceId::parse(ID).expect("id");
    assert_eq!(
        list.apply(announced("Kitchen", ID, 21)),
        ListEvent::Identified { from: at(20), id }
    );
    assert_eq!(list.entries().len(), 2);
}

// covers: C136
#[test]
fn device_text_arrives_without_line_breaks_bidi_or_invisible_characters_and_capped() {
    let spoof = " \u{202E}Kitchen\u{200B}\r\n\u{2028}Speaker\u{2066}\u{0007}\u{009B}\u{FEFF} ";
    let long = "A".repeat(100);
    let capped = "A".repeat(64);
    let (name, model) = (format!("fn={spoof}"), format!("md={long}"));
    let device = CastDevice::from_record(&record(
        "Chromecast-3f2a._googlecast._tcp.local.",
        DEVICE_PORT,
        &[
            format!("id={ID}").as_bytes(),
            name.as_bytes(),
            model.as_bytes(),
        ],
    ))
    .expect("a device");
    assert_eq!(device.name.as_deref(), Some("Kitchen Speaker"));
    assert_eq!(device.model.as_deref(), Some(capped.as_str()));

    let mut members = MemberList::new();
    let cut = format!("{}\u{200D}B", "A".repeat(63));
    let chef = "Chef \u{1F469}\u{200D}\u{1F373}";
    members.apply(&MultizoneMessage::from_payload(
        "MULTIZONE_STATUS",
        json!({"status": {"devices": [
            {"deviceId": ID, "name": spoof},
            {"deviceId": "4f2a8c41d27e4b8f9a06c1d5e7f80b12", "name": chef},
            {"deviceId": "5f2a8c41d27e4b8f9a06c1d5e7f80b12", "name": cut},
        ]}})
        .as_object()
        .expect("an object"),
    ));
    let names: Vec<_> = members
        .members()
        .expect("listed")
        .iter()
        .map(|m| m.name.clone())
        .collect();
    assert_eq!(
        names,
        [
            Some("Kitchen Speaker".to_owned()),
            Some(chef.to_owned()),
            Some("A".repeat(63)),
        ],
        "a joiner inside an emoji stays, one the cut leaves at the end goes"
    );

    let status = ReceiverStatus::from_payload(
        json!({"status": {"applications": [
            {"appId": "CC1AD845", "displayName": spoof, "statusText": long},
        ]}})
        .as_object()
        .expect("an object"),
    );
    let app = &status.applications[0];
    assert_eq!(app.display_name.as_deref(), Some("Kitchen Speaker"));
    assert_eq!(app.status_text.as_deref(), Some(capped.as_str()));

    let media = MediaStatus::list_from_payload(
        json!({"status": [{"playerState": "IDLE", "idleReason": spoof}]})
            .as_object()
            .expect("an object"),
    );
    assert_eq!(
        media[0].idle_reason,
        Some(IdleReason::Other("Kitchen Speaker".to_owned()))
    );
}

/// The C140 vectors: a record's `md` (with `fn` or `ca` where the vector
/// names one) and port, and the kind it gives.
// covers: C138, C139, C140
#[test]
fn a_cast_device_kind_comes_from_md_and_the_group_port_never_the_name() {
    use audiosync_cast::discovery::ProductKind::{self, SetTop, Soundbar, Speaker, Tv, Unknown};
    let id = format!("id={ID}");
    let vectors: &[(&[&str], u16, ProductKind)] = &[
        (&["md=Chromecast"], 8009, SetTop),
        (&["md=chromecast ultra"], 8009, SetTop),
        (&["md=SHIELD Android TV"], 8009, SetTop),
        (&["md=Chromecast Audio"], 8009, Speaker),
        (&["md=Google Nest Mini"], 8009, Speaker),
        (&["md=Google Nest Hub"], 8009, Speaker),
        (&["md=V705-H3"], 8009, Tv),
        (&["md=Bose Smart Ultra Soundbar"], 8009, Soundbar),
        (&["md=SVS Pro SoundBase"], 8009, Soundbar),
        (&["md=Pioneer VSX-831"], 8009, Soundbar),
        (&["md=BRAVIA 4K VH2"], 8009, Tv),
        (&["md=Acme Smart TV 55"], 8009, Tv),
        (&["md=Acme 55-TV"], 8009, Tv),
        (&["md=Acme TVbox"], 8009, Speaker),
        (&["md=JBL Link 20"], 8009, Speaker),
        (&["md=Google Cast Group"], 32187, Speaker),
        (&["md=Chromecast"], 32187, Speaker),
        (&["fn=Living Room TV", "md=Google Home"], 8009, Speaker),
        (&["md=Chromecast", "ca=4100"], 8009, SetTop),
    ];
    for (txt, port, kind) in vectors {
        let mut strings: Vec<&[u8]> = vec![id.as_bytes()];
        strings.extend(txt.iter().map(|s| s.as_bytes()));
        let device = CastDevice::from_record(&record("A._googlecast._tcp.local.", *port, &strings))
            .expect("a device");
        assert_eq!(device.product(), *kind, "{txt:?} on {port}");
    }

    let mut list = DeviceList::new();
    let address = SocketAddr::new(v4(10), 8009);
    list.add_manual(address);
    let entry = list.get(DeviceKey::Manual(address)).expect("listed");
    assert_eq!(entry.product(), Unknown, "added by address");
    let found = record(
        "A._googlecast._tcp.local.",
        8009,
        &[id.as_bytes(), b"md=Chromecast"],
    );
    list.apply(BrowseEvent::Resolved(found));
    let id = DeviceId::parse(ID).expect("id");
    let entry = list.get(DeviceKey::Id(id)).expect("found");
    assert_eq!(entry.product(), SetTop, "found by a browse");
}
