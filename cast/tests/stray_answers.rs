//! An answer from the wrong namespace that carries a pending request's id
//! must not take that request, nor its timeout, out of the pending list: a
//! `RECEIVER_STATUS` does not answer a `LOAD`, and a media error does not
//! answer the receiver `STOP`.

mod common;

use std::time::{Duration, Instant};

use audiosync_cast::channel::{Channel, Event, LOAD_TIMEOUT, STOP_STEP_TIMEOUT};
use audiosync_cast::ids::RequestIds;
use audiosync_cast::media::{LoadRequest, MediaError, Metadata};
use audiosync_cast::message::{
    CastMessage, DEFAULT_MEDIA_RECEIVER, NS_MEDIA, NS_RECEIVER, PLATFORM, SENDER,
};
use common::{app, json_message};
use serde_json::{Value, json};

fn status(request_id: u32, apps: Vec<Value>) -> CastMessage {
    json_message(
        PLATFORM,
        SENDER,
        NS_RECEIVER,
        json!({"type": "RECEIVER_STATUS", "requestId": request_id, "status": {"applications": apps, "volume": {"level": 0.25}}}),
    )
}

fn apps() -> Vec<Value> {
    vec![app(DEFAULT_MEDIA_RECEIVER, "s-1", "t-1")]
}

fn drain(channel: &mut Channel) -> Vec<Event> {
    while channel.poll_outbound().is_some() {}
    std::iter::from_fn(|| channel.poll_event()).collect()
}

/// A running app (requests 100 and 101 answered), the next request 102.
fn running(start: Instant) -> Channel {
    let mut channel = Channel::open(start, RequestIds::starting_at(100));
    channel.handle(start, status(100, Vec::new()));
    channel.launch(start).expect("ready");
    channel.handle(start, status(101, apps()));
    drain(&mut channel);
    channel
}

// covers: C49
#[test]
fn a_receiver_status_with_the_loads_request_id_leaves_the_load_its_timeout() {
    let start = Instant::now();
    let mut channel = running(start);
    channel
        .load(
            start,
            &LoadRequest {
                url: "http://192.0.2.1:8010/stream.wav".to_owned(),
                content_type: "audio/wav".to_owned(),
                metadata: Metadata::default(),
            },
        )
        .expect("loads");
    // The platform answers the LOAD's id 102 with its own status, and the
    // app never sends a MEDIA_STATUS.
    channel.handle(start + Duration::from_millis(100), status(102, apps()));
    let mut events = drain(&mut channel);
    let mut now = start;
    while now < start + LOAD_TIMEOUT + Duration::from_secs(10) {
        now += Duration::from_secs(1);
        channel.handle(now, status(0, apps()));
        channel.tick(now);
        events.extend(drain(&mut channel));
    }
    assert!(!channel.is_ended(), "the channel is alive");
    assert!(
        events.iter().any(|event| matches!(
            event,
            Event::Loaded { .. } | Event::LoadFailed(MediaError::Timeout)
        )),
        "nothing reported the LOAD past its timeout"
    );
}

// covers: C87
#[test]
fn a_media_error_with_the_stops_request_id_leaves_the_stop_its_timeout() {
    let start = Instant::now();
    let mut channel = running(start);
    // No media session, so the receiver STOP goes at once as request 102.
    channel.stop(start);
    drain(&mut channel);
    assert!(!channel.is_ended(), "the STOP waits for its answer");
    channel.handle(
        start + Duration::from_millis(100),
        json_message(
            "t-1",
            SENDER,
            NS_MEDIA,
            json!({"type": "INVALID_REQUEST", "requestId": 102, "reason": "INVALID_COMMAND"}),
        ),
    );
    let mut now = start;
    while now < start + STOP_STEP_TIMEOUT + Duration::from_secs(8) {
        now += Duration::from_millis(500);
        channel.handle(now, status(0, apps()));
        channel.tick(now);
    }
    assert!(channel.is_ended(), "the teardown never closed");
}
