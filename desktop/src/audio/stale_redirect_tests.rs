// S486: a call app is pinned to the default output as it was before this
// stream's switch. A pin left in the record by an earlier stream (its app
// quit before the stop) must not send a new call to that earlier default.

use std::sync::Arc;

use super::app_output::tests::{Calls, Fake, Store, process};
use super::app_output::{AppRedirect, render_interface};
use super::default_output::Role;

const HEADSET: &str = "{0.0.0.00000000}.{usb-headset}";
const SPEAKERS: &str = "{0.0.0.00000000}.{speakers}";
const DISCORD: &str = "C:/Apps/Discord.exe";
const TEAMS: &str = "C:/Apps/Teams.exe";

#[test]
fn a_call_in_a_later_stream_is_pinned_to_that_streams_default_not_an_earlier_one() {
    let discord = [process(20, DISCORD)];
    let teams = [process(30, TEAMS)];
    let calls = Calls::default();
    let mut fake = Fake::new(&calls, &[discord[0].clone(), teams[0].clone()]);
    let mut store = Store {
        calls: Arc::clone(&calls),
        record: None,
        failing: false,
    };
    let mut redirect = AppRedirect::default();

    // First stream: the default before the switch was the USB headset, and
    // Discord in a call is pinned there.
    redirect.pin(&mut fake, &mut store, HEADSET, &discord);
    assert_eq!(
        fake.output(DISCORD, Role::Console),
        render_interface(HEADSET)
    );
    // Discord quits, then the stream stops: its pin stays recorded until it
    // runs again.
    redirect.restore(&mut fake, &mut store, &[]);
    assert!(redirect.pinned_to(DISCORD, HEADSET));

    // Second stream, with the headset unplugged: the default before the
    // switch is now the speakers, and Teams joins a call.
    redirect.pin(&mut fake, &mut store, SPEAKERS, &teams);
    assert_eq!(
        fake.output(TEAMS, Role::Console),
        render_interface(SPEAKERS),
        "the call plays on the headset of the earlier stream, which is gone"
    );
    assert_eq!(
        fake.output(TEAMS, Role::Multimedia),
        render_interface(SPEAKERS)
    );
}

const OLD_SILENT: &str = "{0.0.0.00000000}.{silent-old}";
const NEW_SILENT: &str = "{0.0.0.00000000}.{silent-new}";
const SPOTIFY: &str = "C:/Apps/Spotify.exe";
const CHROME: &str = "C:/Apps/Chrome.exe";

#[test]
fn a_later_stream_redirects_to_its_own_silent_endpoint_and_still_restores_the_earlier_app() {
    let spotify = [process(40, SPOTIFY)];
    let chrome = [process(50, CHROME)];
    let both = [spotify[0].clone(), chrome[0].clone()];
    let calls = Calls::default();
    let mut fake = Fake::new(&calls, &both);
    let mut store = Store {
        calls: Arc::clone(&calls),
        record: None,
        failing: false,
    };
    let mut redirect = AppRedirect::default();

    redirect.redirect(&mut fake, &mut store, OLD_SILENT, &spotify);
    redirect.restore(&mut fake, &mut store, &[]);
    assert_eq!(
        fake.output(SPOTIFY, Role::Console),
        render_interface(OLD_SILENT)
    );

    // A later stream gets a new silent endpoint: the earlier one may be gone.
    redirect.redirect(&mut fake, &mut store, NEW_SILENT, &chrome);
    assert_eq!(
        fake.output(CHROME, Role::Console),
        render_interface(NEW_SILENT),
        "the app went to an earlier stream's silent endpoint"
    );
    // Spotify runs again in this stream: it moves to this stream's endpoint.
    redirect.redirect(&mut fake, &mut store, NEW_SILENT, &spotify);
    assert_eq!(
        fake.output(SPOTIFY, Role::Multimedia),
        render_interface(NEW_SILENT)
    );

    redirect.restore(&mut fake, &mut store, &both);
    for exe in [SPOTIFY, CHROME] {
        assert_eq!(fake.output(exe, Role::Console), "", "{exe}");
        assert_eq!(fake.output(exe, Role::Multimedia), "", "{exe}");
    }
    assert_eq!(store.record, None);
}
