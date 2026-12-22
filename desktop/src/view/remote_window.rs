//! Web Remote (`ui/remote.slint`) and the server behind it.
//!
//! The setting is kept with the windows' own settings and starts the server
//! at launch when it was on. Every refresh publishes the page's snapshot
//! (`crate::remote::snapshot`); the server hands each command from the page
//! to a channel and wakes the event loop, where it is applied like the
//! window's own controls (`crate::remote::actions`) and the result shown and
//! published again. The poll timer also takes commands, in case a wake-up
//! was missed, and writes what the server reports to the debug log, which
//! gets each new pairing code only while it is on (S287), never a device token.
//!
//! While the server listens, a thread reads the networks' profiles, and the
//! window and a notice say so when one is Public.

use std::cell::RefCell;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use audiosync_remote::auth::{DeviceFile, TokenStore};
use audiosync_remote::{Command, Config, RemoteError, RemoteServer};
use slint::{ComponentHandle, SharedString};

use super::{
    App, REMOTE_PUBLIC_NOTICE_ID, RowState, availability, cast_group_note, cast_state, group_note,
    row_state, speaker_kind, with_app,
};
use crate::Strings;
use crate::network_profile::{ProfileSource, PublicNetworkWarning, Watch};
use crate::remote::{self, Action, RemoteSettings, RowText};
use crate::ui_model::{AppState, MasterSource, Notice, NoticeMessage, Speaker};

thread_local! {
    /// The app a command wakes on the event loop's thread.
    static REMOTE_APP: RefCell<Weak<App>> = const { RefCell::new(Weak::new()) };
}

/// Pixels a QR module is drawn with before the window scales it.
const QR_SCALE: usize = 4;

/// How often the networks' profiles are read while the remote listens: a
/// move to a cafe's Wi-Fi shows within this. The tests read more often.
pub(super) const PROFILE_CHECK: Duration =
    Duration::from_millis(if cfg!(test) { 10 } else { 5000 });

/// Why the remote is on but not listening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Problem {
    /// The port can't be listened on: another app has it (`in_use`), or
    /// Windows refuses it, as it does for the ports Hyper-V and WSL reserve.
    Port { in_use: bool },
    /// No randomness for a code, or a malformed page: not the user's to fix.
    Failed,
}

fn problem_for(error: &RemoteError) -> Problem {
    match error {
        RemoteError::Bind(_) => Problem::Port {
            in_use: error.port_in_use(),
        },
        RemoteError::Random | RemoteError::Page(_) => Problem::Failed,
    }
}

/// What Narrator hears as the window's pairing code and lockout go from
/// `shown` to `now`, as VoiceOver does on the Mac: a new code, an expired
/// one, a lockout.
fn pairing_news(strings: &Strings, shown: (&str, bool), now: (&str, bool)) -> Option<SharedString> {
    match now {
        (_, true) if !shown.1 => Some(strings.get_remote_locked()),
        ("", false) if !shown.0.is_empty() => Some(strings.get_remote_no_code()),
        (code, false) if code != shown.0 => {
            Some(strings.invoke_remote_code_label(remote::spaced_digits(code).into()))
        }
        _ => None,
    }
}

/// The running server and what the window shows about it.
pub(super) struct RemoteHost {
    server: Option<RemoteServer>,
    commands: Option<mpsc::Receiver<Command>>,
    problem: Option<Problem>,
    /// The port typed in the window wasn't one the setting takes.
    port_invalid: bool,
    /// Windows' DNS host name, as the page's footer shows it.
    computer_name: String,
    /// The `.local` host the page is at: the name another program announces,
    /// else `computer_name` when it is one.
    host: Option<String>,
    lan_address: Option<Ipv4Addr>,
    /// The addresses the server listens on; the tests keep to loopback.
    pub(super) listen: Vec<IpAddr>,
    /// The paired-device file; `None` keeps the devices in memory.
    pub(super) devices_path: Option<PathBuf>,
    /// The QR code drawn, with the address it holds.
    qr: Option<(String, slint::Image)>,
    /// The devices in the file while the server is off, read when needed.
    devices_offline: Option<usize>,
    /// Forget All Remote Devices couldn't save the empty list.
    forget_failed: bool,
    announcement_timer: slint::Timer,
    /// The networks' profiles; `None` reads none (the tests that don't fake one).
    pub(super) profiles: Option<Arc<dyn ProfileSource>>,
    watch: Option<Watch>,
    public: PublicNetworkWarning,
    /// When the Public network notice last appeared.
    public_since: String,
    /// Its repost mark, taken with `public_since`.
    public_post: u64,
    /// The last reading failed and the log says so; repeats aren't logged.
    profiles_unread: bool,
    /// The port the debug switch started this run's remote on; kept out of
    /// the settings, and dropped once the user changes the setting.
    debug_port: Option<u16>,
}

impl Default for RemoteHost {
    fn default() -> RemoteHost {
        let computer_name = remote::computer_name().unwrap_or_default();
        RemoteHost {
            server: None,
            commands: None,
            problem: None,
            port_invalid: false,
            host: remote::local_host(&computer_name),
            computer_name,
            lan_address: None,
            #[cfg(not(test))]
            listen: Config::default().listen,
            // The wildcard default could make Windows Firewall ask about the test program.
            #[cfg(test)]
            listen: vec![Ipv4Addr::LOCALHOST.into()],
            devices_path: devices_path(),
            qr: None,
            devices_offline: None,
            forget_failed: false,
            announcement_timer: slint::Timer::default(),
            profiles: profile_source(),
            watch: None,
            public: PublicNetworkWarning::default(),
            public_since: String::new(),
            public_post: 0,
            debug_port: None,
            profiles_unread: false,
        }
    }
}

#[cfg(all(windows, not(test)))]
fn profile_source() -> Option<Arc<dyn ProfileSource>> {
    Some(Arc::new(crate::network_profile::NetworkList))
}

/// No Public warning: Linux has no Public network category, and
/// firewalld's default zone is named `public`, so mapping zones would warn
/// on most PCs.
#[cfg(all(target_os = "linux", not(test)))]
fn profile_source() -> Option<Arc<dyn ProfileSource>> {
    Some(Arc::new(crate::network_profile::HomeNetwork))
}

#[cfg(any(not(any(windows, target_os = "linux")), test))]
fn profile_source() -> Option<Arc<dyn ProfileSource>> {
    None
}

#[cfg(all(os_backend, not(test)))]
fn devices_path() -> Option<PathBuf> {
    crate::data_folder::folder().map(|folder| folder.join("remote-devices.json"))
}

#[cfg(any(not(os_backend), test))]
fn devices_path() -> Option<PathBuf> {
    None
}

/// The row texts the window shows, from its strings.
struct StringsText<'a>(Strings<'a>);

impl RowText for StringsText<'_> {
    fn turn_on_at_pc(&self) -> String {
        self.0.get_remote_turn_on_at_pc().into()
    }

    fn source_system(&self) -> String {
        self.0.get_source_system().into()
    }

    fn source_all_except(&self, names: &str) -> String {
        self.0.invoke_source_all_except(names.into()).into()
    }

    fn list_separator(&self) -> String {
        self.0.get_list_separator().into()
    }

    fn source_not_connected(&self) -> String {
        self.0.get_remote_source_not_connected().into()
    }

    fn notice(&self, message: &NoticeMessage) -> String {
        super::notice_text(&self.0, message).into()
    }

    fn kind(&self, speaker: &Speaker) -> String {
        self.0
            .invoke_speaker_kind(speaker_kind(speaker.kind))
            .into()
    }

    fn note(&self, state: &AppState, speaker: &Speaker) -> String {
        let row_state = row_state(state.speaker_state(speaker));
        if row_state == RowState::Taken {
            return self.0.get_in_use_by_another_device().into();
        }
        if let Some(cast) = &speaker.cast {
            let group_note = cast_group_note(&self.0, speaker);
            let note = self
                .0
                .invoke_cast_note(cast_state(cast.state), cast.muted, group_note);
            if !note.is_empty() {
                return note.into();
            }
        }
        let note = self.0.invoke_speaker_availability(
            availability(speaker.availability),
            speaker.code_every_time,
            row_state,
        );
        if !note.is_empty() {
            return note.into();
        }
        let note = self
            .0
            .invoke_row_note(row_state, speaker.name.as_str().into());
        if note.is_empty()
            && speaker
                .cast
                .as_ref()
                .is_some_and(|cast| cast.added_by_address)
        {
            return self.0.get_cast_added_by_address().into();
        }
        if note.is_empty() {
            return group_note(&self.0, speaker).into();
        }
        note.into()
    }
}

fn wake_on_event_loop() {
    // Fails only once the event loop is gone (or in the headless tests); the poll takes the command then.
    let _ = slint::invoke_from_event_loop(|| {
        let app = REMOTE_APP.with(|app| app.borrow().upgrade());
        if let Some(app) = app {
            app.take_remote_commands();
        }
    });
}

impl App {
    /// What runs before the window is first built: the remote host's way back
    /// to the app and the menu item that opens the window.
    pub(super) fn connect_remote_opener(self: &Rc<Self>) {
        REMOTE_APP.with(|app| *app.borrow_mut() = Rc::downgrade(self));
        let w = Rc::downgrade(self);
        self.main
            .on_remote_requested(move || with_app(&w, App::show_remote));
    }

    pub(super) fn connect_remote(self: &Rc<Self>) {
        self.follow_frame(&self.remote_window(), "Web Remote");
        let weak = Rc::downgrade(self);
        let w = weak.clone();
        self.remote_window()
            .on_remote_toggled(move |on| with_app(&w, |app| app.set_remote_on(on)));
        let w = weak.clone();
        self.remote_window()
            .on_new_code_requested(move || with_app(&w, App::new_remote_code));
        let w = weak.clone();
        self.remote_window()
            .on_forget_all_requested(move || with_app(&w, App::forget_remote_devices));
        self.remote_window()
            .on_use_port_enabled(|text, port, failed| {
                u16::try_from(port).is_ok_and(|port| remote::use_port_enabled(&text, port, failed))
            });
        let w = weak.clone();
        self.remote_window().on_port_submitted(move |text| {
            with_app(&w, |app| app.use_remote_port(&text));
        });
        let w = weak.clone();
        self.remote_window().on_close_requested(move || {
            with_app(&w, |app| {
                // A window that fails to hide stays open; the user can still close it.
                let _ = app.remote_window().hide();
            })
        });
        self.remote_window().on_exit_requested(|| {
            let _ = slint::quit_event_loop();
        });
        let w = weak;
        self.remote_window().window().on_close_requested(move || {
            with_app(&w, |app| {
                let _ = app.remote_window().hide();
            });
            slint::CloseRequestResponse::HideWindow
        });
    }

    /// Starts the remote at launch when it was left on or the debug switch
    /// asks for it.
    pub(super) fn restore_remote(&self) {
        let debug_port = remote::debug_switch_port(
            self.log.enabled(),
            std::env::var_os(remote::DEBUG_SWITCH_VAR).as_deref(),
            std::env::var_os(remote::DEBUG_PORT_VAR).as_deref(),
            self.ui.borrow().remote,
        );
        self.restore_remote_with(debug_port);
    }

    pub(super) fn restore_remote_with(&self, debug_port: Option<u16>) {
        if debug_port.is_some() {
            self.remote.borrow_mut().debug_port = debug_port;
            self.log
                .log(|| "remote: on for this run (debug switch)".to_owned());
        }
        if self.ui.borrow().remote.on || debug_port.is_some() {
            self.start_remote();
        }
        self.show_remote_state();
    }

    /// Follows a remote setting read after launch (S212): stopped, then
    /// started as at launch when it is on or the debug switch asks for it.
    pub(super) fn restore_remote_again(&self) {
        self.stop_remote();
        let debug_port = self.remote.borrow().debug_port;
        self.restore_remote_with(debug_port);
    }

    /// Opens the window, or brings it to the front; opening it makes a new
    /// pairing code and ends a lockout.
    pub fn show_remote(&self) {
        let opening = !self.remote_window.is_visible();
        if opening {
            self.rotate_remote_code();
            self.remote.borrow_mut().devices_offline = None;
            self.log.log(|| "web remote: window opened".to_owned());
        }
        self.show_remote_state();
        if let Err(error) = self.remote_window().show() {
            self.show_window_error(&error);
            return;
        }
        self.remote_window().invoke_take_focus();
        crate::platform::bring_to_front(self.remote_window().window());
    }

    fn set_remote_on(&self, on: bool) {
        if self.ui.borrow().remote.on == on {
            return;
        }
        self.ui.borrow_mut().remote.on = on;
        self.remote.borrow_mut().debug_port = None;
        self.remember_view();
        if on {
            self.start_remote();
        } else {
            self.stop_remote();
            self.remote.borrow_mut().problem = None;
        }
        self.show_remote_state();
        self.refresh();
    }

    pub(super) fn remote_listening(&self) -> bool {
        self.remote.borrow().server.is_some()
    }

    fn start_remote(&self) {
        self.stop_remote();
        let debug_port = self.remote.borrow().debug_port;
        let port = debug_port.unwrap_or(self.ui.borrow().remote.port);
        let config = {
            let host = self.remote.borrow();
            Config {
                port,
                listen: host.listen.clone(),
                local_name: host.host.clone(),
                devices_path: host.devices_path.clone(),
                log_pairing_codes: self.log.enabled(),
                ..Config::default()
            }
        };
        let (sender, receiver) = mpsc::channel();
        let started = RemoteServer::start(config, move |command: &Command| {
            if sender.send(command.clone()).is_ok() {
                wake_on_event_loop();
            }
        });
        let mut host = self.remote.borrow_mut();
        host.port_invalid = false;
        host.forget_failed = false;
        match started {
            Ok(server) => {
                self.log
                    .log(|| format!("web remote: listening on port {}", server.port()));
                host.server = Some(server);
                host.commands = Some(receiver);
                host.problem = None;
                host.watch = host
                    .profiles
                    .clone()
                    .map(|source| Watch::start(source, PROFILE_CHECK));
            }
            Err(error) => {
                self.log
                    .log(|| format!("web remote: didn't start on port {port} ({error})"));
                host.problem = Some(problem_for(&error));
            }
        }
        drop(host);
        self.publish_remote(&self.snapshot());
    }

    fn stop_remote(&self) {
        let server = {
            let mut host = self.remote.borrow_mut();
            host.commands = None;
            host.watch = None;
            host.public = PublicNetworkWarning::default();
            host.profiles_unread = false;
            host.server.take()
        };
        if let Some(server) = server {
            self.log_remote_events(&server);
            server.stop();
            self.log.log(|| "web remote: stopped".to_owned());
        }
        self.remote.borrow_mut().devices_offline = None;
    }

    fn log_remote_events(&self, server: &RemoteServer) {
        while let Some(event) = server.poll_event() {
            self.log.log(|| event.to_string());
        }
    }

    fn rotate_remote_code(&self) {
        let host = self.remote.borrow();
        if let Some(server) = host.server.as_ref()
            && let Err(error) = server.rotate_code()
        {
            self.log
                .log(|| format!("web remote: no new pairing code ({error})"));
        }
    }

    fn new_remote_code(&self) {
        self.rotate_remote_code();
        self.log.log(|| "web remote: new pairing code".to_owned());
        self.show_remote_state();
    }

    /// Forgets every paired device, through the server while it runs, else
    /// in the file it reads at its next start.
    fn forget_remote_devices(&self) {
        let saved = {
            let host = self.remote.borrow();
            match host.server.as_ref() {
                Some(server) => server.forget_all(),
                None => {
                    let (mut store, _) = TokenStore::open(host.devices_path.clone());
                    DeviceFile::default().save(store.clear())
                }
            }
        };
        match &saved {
            Ok(()) => self
                .log
                .log(|| "web remote: every device forgotten".to_owned()),
            Err(error) => self
                .log
                .log(|| format!("web remote: the forgotten devices weren't saved ({error})")),
        }
        {
            let mut host = self.remote.borrow_mut();
            host.forget_failed = saved.is_err();
            host.devices_offline = None;
        }
        self.show_remote_state();
        if saved.is_err() {
            self.announce_remote(self.strings().get_remote_forget_failed());
        }
    }

    /// Has Narrator say `text` in the web remote window while it shows, as
    /// [`App::announce`] does in the main window.
    fn announce_remote(&self, text: SharedString) {
        if !self.remote_window.is_visible() {
            return;
        }
        self.remote_window().set_announcement(text);
        let window = self.remote_window().as_weak();
        self.remote.borrow().announcement_timer.start(
            slint::TimerMode::SingleShot,
            super::ANNOUNCEMENT_CLEARS_AFTER,
            move || {
                if let Some(window) = window.upgrade() {
                    window.set_announcement(SharedString::new());
                }
            },
        );
    }

    fn use_remote_port(&self, text: &str) {
        let Some(port) = remote::parse_port(text) else {
            self.remote.borrow_mut().port_invalid = true;
            self.show_remote_state();
            return;
        };
        let failed = matches!(self.remote.borrow().problem, Some(Problem::Port { .. }));
        // Enter submits past the disabled Use Port button.
        if !remote::use_port_enabled(text, self.ui.borrow().remote.port, failed) {
            self.remote.borrow_mut().port_invalid = false;
            self.show_remote_state();
            return;
        }
        self.ui.borrow_mut().remote = RemoteSettings { on: true, port };
        self.remote.borrow_mut().debug_port = None;
        self.remember_view();
        self.start_remote();
        self.show_remote_state();
    }

    /// Applies the commands the page sent since the last call, then shows
    /// and publishes the result.
    pub(super) fn take_remote_commands(&self) {
        let commands: Vec<Command> = match self.remote.borrow().commands.as_ref() {
            Some(receiver) => receiver.try_iter().collect(),
            None => return,
        };
        if commands.is_empty() {
            return;
        }
        for command in &commands {
            let state = self.snapshot();
            let actions = {
                let ui = self.ui.borrow();
                remote::actions(command, &state, |speaker| {
                    ui.listed_virtual.lists(speaker, ui.show_virtual)
                })
            };
            match actions {
                Ok(actions) => {
                    let mut backend = self.backend.borrow_mut();
                    for action in actions {
                        match action {
                            Action::Enable { id, on } => {
                                backend.set_speaker_enabled_from_phone(&id, on);
                            }
                            Action::Volume { id, volume } => {
                                backend.hold_speaker_volume_for_phone(&id);
                                backend.set_speaker_volume(&id, volume);
                            }
                            Action::Delay { id, ms } => backend.set_speaker_delay(&id, ms),
                            Action::AirPlayDelay { ms } => backend.set_airplay_delay(ms),
                            Action::UnmuteMaster => backend.mute_master(false),
                            Action::Master { volume, epoch } => {
                                let epoch = epoch.unwrap_or_else(|| backend.master_epoch());
                                backend.slide_master_volume(volume, epoch, MasterSource::Remote);
                            }
                            Action::ToggleZone { id, keep_off } => {
                                backend.toggle_zone_from_phone(&id, &keep_off);
                            }
                            Action::ZoneVolume { id, volume } => {
                                backend.set_zone_volume(&id, volume);
                            }
                            Action::RecallPreset { id, keep_off } => {
                                backend.recall_preset_from_phone(&id, &keep_off);
                            }
                            Action::Source { id } => backend.select_source(&id),
                            Action::Mix { apps } => backend.select_mix(&apps),
                        }
                    }
                }
                Err(refusal) => self
                    .log
                    .log(|| format!("web remote: a change was refused ({refusal:?})")),
            }
            self.forget_curve_left();
        }
        self.refresh();
    }

    /// Hands the page the snapshot of `state`, while the remote listens.
    pub(super) fn publish_remote(&self, state: &AppState) {
        let host = self.remote.borrow();
        let Some(server) = host.server.as_ref() else {
            return;
        };
        let snapshot = {
            let ui = self.ui.borrow();
            let card = self.now_playing.borrow();
            remote::snapshot(
                state,
                |speaker| ui.listed_virtual.lists(speaker, ui.show_virtual),
                card.track(),
                &host.computer_name,
                &StringsText(self.strings()),
            )
        };
        server.publish(snapshot);
    }

    /// What the poll timer does for the remote: takes commands, logs what
    /// the server reports, and keeps the open window current (a code expires,
    /// a phone pairs, the computer gets a new name).
    pub(super) fn poll_remote(&self) {
        self.take_remote_commands();
        if let Some(server) = self.remote.borrow().server.as_ref() {
            self.log_remote_events(server);
        }
        self.read_network_profiles();
        self.follow_computer_name();
        if self.remote_window.is_visible() {
            self.show_remote_state();
        }
    }

    /// Takes a new computer name while the remote listens, in place: a restart
    /// would make a new code and end a lockout.
    fn follow_computer_name(&self) {
        let Some(name) = remote::computer_name() else {
            return;
        };
        {
            let mut host = self.remote.borrow_mut();
            let announced = host.watch.as_ref().and_then(Watch::local_name);
            let local = announced
                .and_then(|name| remote::local_host(&name))
                .or_else(|| remote::local_host(&name));
            let Some(server) = host.server.as_ref() else {
                return;
            };
            if name == host.computer_name && local == host.host {
                return;
            }
            server.set_local_name(local.as_deref());
            host.computer_name = name;
            host.host = local;
        }
        self.log
            .log(|| "web remote: follows the computer's new local name".to_owned());
        self.publish_remote(&self.snapshot());
    }

    /// Takes the newest profile reading, and shows what it changed.
    fn read_network_profiles(&self) {
        let public = {
            let mut host = self.remote.borrow_mut();
            let Some(reading) = host.watch.as_ref().and_then(Watch::latest) else {
                return;
            };
            if reading.is_none() {
                if !host.profiles_unread {
                    host.profiles_unread = true;
                    self.log.log(|| {
                        "web remote: Windows didn't say which networks are Public".to_owned()
                    });
                }
                return;
            }
            host.profiles_unread = false;
            let was = host.public;
            if !host.public.read(reading.as_deref()) {
                return;
            }
            if host.public.notice() && !was.notice() {
                host.public_since = crate::platform::notice_time();
                host.public_post = crate::ui_model::next_post();
            }
            (host.public.public() != was.public()).then_some(host.public.public())
        };
        if let Some(public) = public {
            self.log.log(|| {
                format!(
                    "web remote: {} connected network is Public",
                    if public { "a" } else { "no" }
                )
            });
        }
        self.refresh();
    }

    /// The notice while the remote listens on a Public network.
    pub(super) fn remote_public_notice(&self) -> Option<Notice> {
        let host = self.remote.borrow();
        (host.server.is_some() && host.public.notice()).then(|| Notice {
            id: REMOTE_PUBLIC_NOTICE_ID,
            subject: "web remote on a public network".to_owned(),
            message: NoticeMessage::RemoteOnPublicNetwork,
            time: host.public_since.clone(),
            post: host.public_post,
        })
    }

    /// Dismisses the Public network notice if `id` is its id; returns
    /// whether it was showing.
    pub(super) fn dismiss_remote_notice(&self, id: u64) -> bool {
        id == REMOTE_PUBLIC_NOTICE_ID && self.remote.borrow_mut().public.dismiss()
    }

    /// Fills the window from the setting and the server.
    pub(super) fn show_remote_state(&self) {
        let Some(window) = self.remote_window.built() else {
            return;
        };
        let settings = self.ui.borrow().remote;
        let window = &window;
        let mut host = self.remote.borrow_mut();
        window.set_remote_on(settings.on);
        window.set_port(i32::from(settings.port));
        window.set_port_problem(matches!(host.problem, Some(Problem::Port { .. })));
        window.set_port_in_use(host.problem == Some(Problem::Port { in_use: true }));
        window.set_port_invalid(host.port_invalid);
        window.set_problem(match host.problem {
            Some(Problem::Failed) => self.strings().get_remote_failed(),
            _ => SharedString::default(),
        });
        window.set_forget_failed(host.forget_failed);
        let devices = match host.server.as_ref() {
            Some(server) => server.device_count(),
            None => {
                let path = host.devices_path.clone();
                *host
                    .devices_offline
                    .get_or_insert_with(|| TokenStore::open(path).0.len())
            }
        };
        window.set_devices(i32::try_from(devices).unwrap_or(i32::MAX));
        window.set_public_network(host.server.is_some() && host.public.public());
        let Some(server) = host.server.as_ref() else {
            window.set_listening(false);
            return;
        };
        let port = server.port();
        let code = server.pairing_code().unwrap_or_default();
        let locked = server.pairing_locked();
        let news = pairing_news(
            &self.strings(),
            (&window.get_code(), window.get_locked()),
            (&code, locked),
        );
        window.set_code(code.as_str().into());
        window.set_code_spoken(remote::spaced_digits(&code).into());
        window.set_locked(locked);
        let local = host
            .host
            .as_deref()
            .map(|name| remote::local_url(name, port));
        window.set_local_address(local.clone().unwrap_or_default().into());
        // The PC may have moved to another network since the remote started. Windows and Linux
        // read their adapters on the profile thread; without that thread the route alone is cheap.
        host.lan_address = match host.watch.as_ref() {
            Some(watch) => watch.lan_address(),
            None => remote::lan_address(),
        };
        let ip = host
            .lan_address
            .map(|address| remote::ip_url(address, port));
        window.set_ip_address(ip.clone().unwrap_or_default().into());
        let wanted = local.or(ip);
        let drawn = host.qr.as_ref().map(|(text, _)| text.clone());
        if wanted != drawn {
            host.qr = wanted.and_then(|address| {
                let (side, pixels) = remote::qr_pixels(&address, QR_SCALE)?;
                let side = u32::try_from(side).ok()?;
                let mut buffer = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(side, side);
                for (pixel, [r, g, b]) in buffer.make_mut_slice().iter_mut().zip(pixels) {
                    *pixel = slint::Rgb8Pixel { r, g, b };
                }
                Some((address, slint::Image::from_rgb8(buffer)))
            });
        }
        window.set_has_qr(host.qr.is_some());
        window.set_qr(
            host.qr
                .as_ref()
                .map(|(_, image)| image.clone())
                .unwrap_or_default(),
        );
        window.set_listening(true);
        drop(host);
        if let Some(news) = news {
            self.announce_remote(news);
        }
    }

    /// Stops the server as the app quits, so no command arrives after the backend.
    pub fn stop_remote_at_exit(&self) {
        self.stop_remote();
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};

    use slint::ComponentHandle;

    use slint::platform::Key;

    use std::sync::Arc;

    use audiosync_airplay::discovery::Device;
    use audiosync_airplay::error::ErrorKind;
    use audiosync_airplay::sender::SpeakerState as AirPlayState;

    use super::super::tests::{app_over, draw_frames, hold_clock, leaked, let_notice_close, press};
    use crate::adapter::AudioAdapter;
    use crate::audio::airplay::tests::{Call, FakeAirPlay, OPEN_TXT, airplay2_tv, device, id_of};
    use crate::audio::pairings::PairingStore;
    use crate::audio::pairings::tests::homekit;
    use crate::debug_log::DebugLog;
    use crate::network_profile::{Category, ProfileSource};
    use crate::remote::RemoteSettings;
    use crate::ui_model::{MockBackend, NoticeMessage};

    fn free_port() -> u16 {
        // Scattered below the system's range per process and call, so another
        // process takes one around this test only by rare chance.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        loop {
            let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mixed =
                ((u64::from(std::process::id()) << 32) | next).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let port = 10_000 + u16::try_from((mixed >> 32) % 22_768).expect("below 22768");
            if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
                return port;
            }
        }
    }

    #[test]
    fn a_test_port_is_below_the_range_the_system_hands_out() {
        // Other processes' port-0 binds and connections take ports from there.
        assert!(!(32768..=65535).contains(&free_port()));
    }

    fn over_loopback(backend: MockBackend) -> std::rc::Rc<super::App> {
        let app = app_over(backend);
        app.remote.borrow_mut().listen = vec![Ipv4Addr::LOCALHOST.into()];
        app
    }

    fn get_state(port: u16) -> String {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connected");
        write!(
            stream,
            "GET /api/state HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        )
        .expect("sent");
        let mut answer = String::new();
        stream.read_to_string(&mut answer).expect("read");
        answer
    }

    /// The cookie pairing with `code` gives.
    fn pair(port: u16, code: &str) -> String {
        let body = format!("{{\"code\":\"{code}\"}}");
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connected");
        write!(
            stream,
            "POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .expect("sent");
        let mut answer = String::new();
        stream.read_to_string(&mut answer).expect("read");
        answer
            .lines()
            .find_map(|line| line.strip_prefix("Set-Cookie: "))
            .and_then(|cookie| cookie.split(';').next())
            .unwrap_or_else(|| panic!("no cookie: {answer}"))
            .to_owned()
    }

    /// The state answer to `cookie`, empty when nothing answers.
    fn state_as(port: u16, cookie: &str) -> String {
        let Ok(mut stream) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)) else {
            return String::new();
        };
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
        let _ = write!(
            stream,
            "GET /api/state HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
        );
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        answer
    }

    #[test]
    fn escape_closes_the_window_from_the_switch() {
        let app = over_loopback(MockBackend::new());
        let window = leaked(app.remote_window());
        app.main.invoke_remote_requested();
        draw_frames();
        assert!(window.is_visible());
        press(window, Key::Escape);
        assert!(!window.is_visible(), "Escape closes it");
        app.main.invoke_remote_requested();
        assert!(window.is_visible(), "it opens again");
    }

    #[test]
    fn file_web_remote_opens_the_window_and_the_switch_is_kept() {
        let app = over_loopback(MockBackend::new());
        app.main.invoke_remote_requested();
        assert!(app.remote_window.is_visible());
        assert!(!app.remote_window().get_remote_on(), "off by default");
        assert!(!app.remote_listening());

        let port = free_port();
        app.ui.borrow_mut().remote.port = port;
        app.remote_window().invoke_remote_toggled(true);
        assert!(app.remote_listening(), "on, it listens");
        assert!(app.remote_window().get_listening());
        assert_eq!(app.remote_window().get_code().len(), 6);
        assert_eq!(app.remote_window().get_devices(), 0);
        assert_eq!(
            app.backend.borrow().view_settings().remote,
            RemoteSettings { on: true, port },
            "kept with the windows' settings"
        );
        // Not paired, so the API turns the request down: the server answers.
        assert!(get_state(port).starts_with("HTTP/1.1 401"));
        let cookie = pair(port, &app.remote_window().get_code());
        assert!(state_as(port, &cookie).starts_with("HTTP/1.1 200"));

        app.remote_window().invoke_remote_toggled(false);
        assert!(!app.remote_listening());
        assert!(!app.remote_window().get_listening());
        assert!(!app.backend.borrow().view_settings().remote.on);
        // Another process binds the port once it is free, as parallel test runs do.
        let _other = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok();
        // Only our server lets this cookie in.
        assert!(
            !state_as(port, &cookie).starts_with("HTTP/1.1 200"),
            "closed"
        );
    }

    // covers: S379
    #[test]
    fn quit_stops_the_remote_before_the_settings_are_saved() {
        let backend = MockBackend::new();
        let on_save = backend.on_save.clone();
        let app = over_loopback(backend);
        app.ui.borrow_mut().remote.port = free_port();
        app.remote_window().invoke_remote_toggled(true);
        assert!(app.remote_listening());
        let listening_at_save = std::rc::Rc::new(std::cell::Cell::new(None));
        let set = on_save.set(Box::new({
            let app = std::rc::Rc::downgrade(&app);
            let listening = listening_at_save.clone();
            move || listening.set(app.upgrade().map(|app| app.remote_listening()))
        }));
        assert!(set.is_ok());
        app.at_quit();
        assert_eq!(
            listening_at_save.get(),
            Some(false),
            "no phone pairs or sends a command while the rest winds down"
        );
        assert!(!app.remote_listening());
    }

    // covers: S379
    #[cfg(windows)]
    #[test]
    fn the_end_of_a_windows_session_stops_the_remote_before_the_settings_are_saved() {
        let backend = MockBackend::new();
        let on_save = backend.on_save.clone();
        let app = over_loopback(backend);
        app.ui.borrow_mut().remote.port = free_port();
        app.remote_window().invoke_remote_toggled(true);
        assert!(app.remote_listening());
        let listening_at_save = std::rc::Rc::new(std::cell::Cell::new(None));
        let set = on_save.set(Box::new({
            let app = std::rc::Rc::downgrade(&app);
            let listening = listening_at_save.clone();
            move || listening.set(app.upgrade().map(|app| app.remote_listening()))
        }));
        assert!(set.is_ok());
        app.at_session_end();
        assert_eq!(listening_at_save.get(), Some(false));
        assert!(!app.remote_listening());
    }

    // covers: S368
    #[test]
    fn web_remote_chosen_again_while_its_window_shows_keeps_the_code() {
        let app = over_loopback(MockBackend::new());
        app.ui.borrow_mut().remote.port = free_port();
        app.remote_window().invoke_remote_toggled(true);
        app.main.invoke_remote_requested();
        assert!(app.remote_window.is_visible());
        let code = current_code(&app);
        app.main.invoke_remote_requested();
        assert_eq!(current_code(&app), code);
    }

    // covers: S212
    #[test]
    fn a_remote_setting_read_after_launch_starts_or_stops_the_remote() {
        let backend = MockBackend::new();
        let late_view = backend.late_view.clone();
        let app = over_loopback(backend);
        let port = free_port();
        *late_view.borrow_mut() = Some(crate::ui_model::ViewSettings {
            remote: RemoteSettings { on: true, port },
            ..crate::ui_model::ViewSettings::default()
        });
        app.poll();
        assert!(app.remote_listening(), "on in the file, it listens");
        *late_view.borrow_mut() = Some(crate::ui_model::ViewSettings::default());
        app.poll();
        assert!(!app.remote_listening(), "off in the file, it stops");
    }

    // covers: S212
    #[test]
    fn a_late_read_with_the_same_remote_setting_keeps_the_server_and_its_code() {
        let backend = MockBackend::new();
        let late_view = backend.late_view.clone();
        let app = over_loopback(backend);
        let port = free_port();
        app.ui.borrow_mut().remote.port = port;
        app.remote_window().invoke_remote_toggled(true);
        let code = app.remote_window().get_code();
        *late_view.borrow_mut() = Some(crate::ui_model::ViewSettings {
            remote: RemoteSettings { on: true, port },
            ..crate::ui_model::ViewSettings::default()
        });
        app.poll();
        assert!(app.remote_listening());
        assert_eq!(app.remote_window().get_code(), code);
    }

    #[test]
    fn opening_the_window_again_makes_a_new_code() {
        let app = over_loopback(MockBackend::new());
        app.ui.borrow_mut().remote.port = free_port();
        app.main.invoke_remote_requested();
        app.remote_window().invoke_remote_toggled(true);
        let first = app.remote_window().get_code();
        app.remote_window().invoke_close_requested();
        assert!(!app.remote_window.is_visible());
        assert!(
            app.remote_listening(),
            "closing the window keeps the remote on"
        );
        app.main.invoke_remote_requested();
        let second = app.remote_window().get_code();
        assert_eq!(second.len(), 6);
        assert_ne!(first, second, "a new code (one in a million to fail)");
        app.remote_window().invoke_new_code_requested();
        assert_ne!(app.remote_window().get_code(), second);
    }

    // covers: S368
    #[test]
    fn narrator_hears_a_new_pairing_code() {
        let app = over_loopback(MockBackend::new());
        app.ui.borrow_mut().remote.port = free_port();
        app.main.invoke_remote_requested();
        let said = || app.remote_window().get_announcement().to_string();
        let spoken = || {
            format!(
                "Pairing code {}",
                crate::remote::spaced_digits(&current_code(&app))
            )
        };
        app.remote_window().invoke_remote_toggled(true);
        assert_eq!(said(), spoken(), "the remote turned on");
        app.remote_window().invoke_new_code_requested();
        assert_eq!(said(), spoken(), "New Code");
    }

    // covers: S368
    #[test]
    fn narrator_hears_an_expired_code_and_a_lockout_once() {
        let app = over_loopback(MockBackend::new());
        let strings = app.strings();
        let news = |shown, now| super::pairing_news(&strings, shown, now);
        let expired = Some(strings.get_remote_no_code());
        assert_eq!(news(("123456", false), ("", false)), expired);
        assert_eq!(news(("", false), ("", false)), None);
        let locked = Some(strings.get_remote_locked());
        assert_eq!(news(("123456", false), ("123456", true)), locked);
        assert_eq!(news(("123456", true), ("654321", true)), None);
    }

    #[test]
    fn a_port_in_use_is_said_and_another_port_can_be_picked() {
        let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a port");
        let busy = taken.local_addr().expect("its address").port();
        let app = over_loopback(MockBackend::new());
        app.ui.borrow_mut().remote.port = busy;
        app.main.invoke_remote_requested();
        app.remote_window().invoke_remote_toggled(true);
        assert!(app.remote_window().get_remote_on(), "the setting stays on");
        assert!(app.remote_window().get_port_problem());
        assert!(app.remote_window().get_port_in_use());
        assert_eq!(app.remote_window().get_port(), i32::from(busy));
        assert!(!app.remote_window().get_listening());

        app.remote_window().invoke_port_submitted("80".into());
        assert!(app.remote_window().get_port_invalid());
        assert!(app.remote_window().get_port_in_use(), "nothing changed");
        let use_port = |text: &str| {
            app.remote_window().invoke_use_port_enabled(
                text.into(),
                app.remote_window().get_port(),
                app.remote_window().get_port_problem(),
            )
        };
        assert!(!use_port("80"));
        assert!(use_port(&busy.to_string()), "the same port again retries");

        let free = free_port();
        assert!(use_port(&free.to_string()));
        app.remote_window()
            .invoke_port_submitted(free.to_string().into());
        assert!(!app.remote_window().get_port_in_use());
        assert!(!app.remote_window().get_port_invalid());
        assert!(app.remote_window().get_listening());
        assert_eq!(app.backend.borrow().view_settings().remote.port, free);
    }

    #[test]
    fn any_bind_error_offers_another_port_and_only_a_taken_one_says_another_app() {
        use std::io::{Error, ErrorKind};

        use audiosync_remote::RemoteError;

        use super::{Problem, problem_for};
        let bind = |kind| RemoteError::Bind(Error::from(kind));
        // A port Hyper-V or WSL reserves fails with WSAEACCES.
        assert_eq!(
            problem_for(&bind(ErrorKind::PermissionDenied)),
            Problem::Port { in_use: false }
        );
        assert_eq!(
            problem_for(&bind(ErrorKind::AddrInUse)),
            Problem::Port { in_use: true }
        );
        assert_eq!(problem_for(&RemoteError::Random), Problem::Failed);
    }

    #[test]
    fn a_port_windows_refuses_shows_the_port_field_without_the_raw_error() {
        let app = over_loopback(MockBackend::new());
        // Not this machine's address: binding fails, and not because the port is taken.
        app.remote.borrow_mut().listen = vec![Ipv4Addr::new(192, 0, 2, 1).into()];
        app.main.invoke_remote_requested();
        app.remote_window().invoke_remote_toggled(true);
        assert!(app.remote_window().get_port_problem());
        assert!(!app.remote_window().get_port_in_use());
        assert_eq!(app.remote_window().get_problem(), "", "no raw OS error");
        assert!(!app.remote_window().get_listening());

        app.remote.borrow_mut().listen = vec![Ipv4Addr::LOCALHOST.into()];
        let free = free_port();
        app.remote_window()
            .invoke_port_submitted(free.to_string().into());
        assert!(!app.remote_window().get_port_problem());
        assert!(app.remote_window().get_listening());
    }

    #[test]
    fn forget_all_works_while_the_remote_is_off_and_says_when_it_wasnt_saved() {
        let dir = crate::debug_log::test_dir("remote-forget");
        let path = dir.join("remote-devices.json");
        std::fs::write(
            &path,
            format!(r#"{{"version": 1, "devices": ["{}"]}}"#, "ab".repeat(32)),
        )
        .expect("written");
        let app = over_loopback(MockBackend::new());
        app.remote.borrow_mut().devices_path = Some(path.clone());
        app.main.invoke_remote_requested();
        assert!(!app.remote_window().get_remote_on());
        assert_eq!(app.remote_window().get_devices(), 1, "read from the file");
        app.remote_window().invoke_forget_all_requested();
        assert_eq!(app.remote_window().get_devices(), 0);
        assert!(!app.remote_window().get_forget_failed());
        let kept = std::fs::read_to_string(&path).expect("read");
        assert!(!kept.contains(&"ab".repeat(32)), "the file forgets it too");

        // A file where a folder should be: the list can't be saved.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, "").expect("written");
        app.remote.borrow_mut().devices_path = Some(blocker.join("remote-devices.json"));
        app.remote_window().invoke_forget_all_requested();
        assert!(app.remote_window().get_forget_failed());
        assert_eq!(
            app.remote_window().get_announcement(),
            app.strings().get_remote_forget_failed()
        );
    }

    fn current_code(app: &super::App) -> String {
        let host = app.remote.borrow();
        host.server
            .as_ref()
            .and_then(audiosync_remote::RemoteServer::pairing_code)
            .expect("a code in force")
    }

    // covers: S373 (a computer renamed while the remote runs)
    #[test]
    fn a_new_computer_name_replaces_the_old_one_while_the_remote_runs() {
        let app = over_loopback(MockBackend::new());
        // The name read at launch; the computer has another one by now.
        app.remote.borrow_mut().host = Some("den".to_owned());
        let port = free_port();
        app.ui.borrow_mut().remote.port = port;
        app.remote_window().invoke_remote_toggled(true);
        assert!(app.remote_listening());
        app.poll();
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connected");
        write!(
            stream,
            "GET /api/state HTTP/1.1\r\nHost: den.local:{port}\r\nConnection: close\r\n\r\n"
        )
        .expect("sent");
        let mut answer = String::new();
        stream.read_to_string(&mut answer).expect("read");
        assert!(answer.starts_with("HTTP/1.1 403 "), "{answer}");
    }

    // Enter in the port field submits past the disabled Use Port button.
    // covers: S379
    #[test]
    fn submitting_the_port_in_use_keeps_the_remote_and_its_code() {
        let app = over_loopback(MockBackend::new());
        let port = free_port();
        app.ui.borrow_mut().remote.port = port;
        app.remote_window().invoke_remote_toggled(true);
        assert!(app.remote_listening());
        let code = current_code(&app);
        app.remote_window()
            .invoke_port_submitted(port.to_string().into());
        assert!(app.remote_listening());
        assert_eq!(current_code(&app), code, "the remote started again");
    }

    // covers: S288
    #[test]
    fn the_debug_switch_starts_the_remote_for_this_run_and_saves_nothing() {
        use crate::debug_log::{self, DebugLog};

        let path = debug_log::test_dir("remote-switch").join(debug_log::FILE_NAME);
        let log = DebugLog::new(Some(path.clone()));
        let app = super::super::tests::app_logging(MockBackend::new(), log.clone());
        app.remote.borrow_mut().listen = vec![Ipv4Addr::LOCALHOST.into()];
        let before = app.backend.borrow().view_settings();
        assert!(!before.remote.on);

        app.restore_remote_with(None);
        assert!(!app.remote_listening(), "no switch, no remote");

        let port = free_port();
        app.restore_remote_with(Some(port));
        assert!(app.remote_listening());
        assert_eq!(
            app.remote.borrow().server.as_ref().map(|s| s.port()),
            Some(port)
        );
        app.remember_view();
        assert_eq!(
            app.backend.borrow().view_settings(),
            before,
            "the saved setting stays off with its port"
        );
        assert!(log.flush(debug_log::TEST_FLUSH));
        debug_log::assert_in_order(
            &debug_log::read_messages(&path),
            &[
                "remote: on for this run (debug switch)",
                &format!("web remote: listening on port {port}"),
            ],
        );
    }

    // covers: S287
    #[test]
    fn the_debug_log_gets_each_pairing_code_and_a_normal_run_none() {
        use crate::debug_log::{self, DebugLog};

        let path = debug_log::test_dir("remote-codes").join(debug_log::FILE_NAME);
        let log = DebugLog::new(Some(path.clone()));
        let app = super::super::tests::app_logging(MockBackend::new(), log.clone());
        app.remote.borrow_mut().listen = vec![Ipv4Addr::LOCALHOST.into()];
        app.ui.borrow_mut().remote.port = free_port();
        app.remote_window().invoke_remote_toggled(true);
        let first = current_code(&app);
        app.remote_window().invoke_new_code_requested();
        let second = current_code(&app);
        app.poll_remote();
        app.remote_window().invoke_remote_toggled(false);
        assert!(log.flush(debug_log::TEST_FLUSH));
        let messages = debug_log::read_messages(&path);
        debug_log::assert_in_order(
            &messages,
            &[
                &format!("remote: pairing code {first} (debug only)"),
                &format!("remote: pairing code {second} (debug only)"),
            ],
        );

        let quiet = over_loopback(MockBackend::new());
        quiet.ui.borrow_mut().remote.port = free_port();
        quiet.remote_window().invoke_remote_toggled(true);
        quiet.remote_window().invoke_new_code_requested();
        let host = quiet.remote.borrow();
        let server = host.server.as_ref().expect("listening");
        let events: Vec<String> = std::iter::from_fn(|| server.poll_event())
            .map(|event| event.to_string())
            .collect();
        assert!(
            events.iter().all(|line| !line.contains("pairing code")),
            "{events:?}"
        );
    }

    #[test]
    fn a_command_from_the_page_works_like_the_windows_controls() {
        let app = over_loopback(MockBackend::new());
        app.ui.borrow_mut().remote.port = free_port();
        app.remote_window().invoke_remote_toggled(true);
        let state = app.snapshot();
        let speaker = state
            .speakers
            .iter()
            .find(|speaker| {
                !speaker.enabled
                    && speaker.availability == crate::ui_model::Availability::Open
                    && speaker.kind != crate::ui_model::SpeakerKind::Virtual
            })
            .expect("a speaker that is off")
            .id
            .clone();
        let sender = {
            // The channel the server's callback feeds.
            let (sender, receiver) = std::sync::mpsc::channel();
            app.remote.borrow_mut().commands = Some(receiver);
            sender
        };
        sender
            .send(audiosync_remote::Command::Speaker {
                id: speaker.clone(),
                change: audiosync_remote::SpeakerChange {
                    on: Some(true),
                    volume: Some(20.0),
                    ..Default::default()
                },
            })
            .expect("sent");
        sender
            .send(audiosync_remote::Command::Master {
                volume: 40.0,
                epoch: None,
            })
            .expect("sent");
        sender
            .send(audiosync_remote::Command::Speaker {
                id: "gone".to_owned(),
                change: audiosync_remote::SpeakerChange {
                    on: Some(true),
                    ..Default::default()
                },
            })
            .expect("sent");
        app.poll_remote();
        let state = app.snapshot();
        let turned = state.speaker(&speaker).expect("still there");
        assert!(turned.enabled);
        assert_eq!(turned.volume, 20.0);
        assert!(state.running, "turning a speaker on starts streaming");
        assert_eq!(state.master_volume, 40.0);
    }

    // covers: S502
    #[test]
    fn a_master_the_phone_took_before_the_app_put_it_on_another_number_moves_nothing() {
        let app = over_loopback(MockBackend::new());
        let sender = {
            let (sender, receiver) = std::sync::mpsc::channel();
            app.remote.borrow_mut().commands = Some(receiver);
            sender
        };
        app.update(|b| b.set_master_volume(70.0));
        let taken = app.snapshot().master.epoch;
        app.update(|b| b.renumber_master(21.0));
        let slide = |volume, epoch| {
            let command = audiosync_remote::Command::Master { volume, epoch };
            sender.send(command).expect("sent");
            app.poll_remote();
            app.snapshot().master_volume
        };
        assert_eq!(slide(68.0, Some(taken)), 21.0);
        let now = app.snapshot().master.epoch;
        assert_eq!(slide(20.0, Some(now)), 20.0);
        // Anything but a slider asks for the level it names.
        assert_eq!(slide(30.0, None), 30.0);
    }

    #[test]
    fn a_source_picked_on_the_page_is_the_windows_pick() {
        let app = over_loopback(MockBackend::new());
        let sender = {
            let (sender, receiver) = std::sync::mpsc::channel();
            app.remote.borrow_mut().commands = Some(receiver);
            sender
        };
        let pick = |id: &str| audiosync_remote::Command::Source { id: id.to_owned() };
        sender.send(pick("input:line")).expect("sent");
        sender.send(pick("app:gone")).expect("sent");
        app.poll_remote();
        assert_eq!(app.snapshot().source_id, "input:line");
    }

    #[test]
    fn the_page_sets_the_airplay_delay_and_cant_turn_on_a_speaker_that_asks_for_a_code() {
        let app = over_loopback(MockBackend::new());
        let state = app.snapshot();
        let airplay = |availability| {
            state
                .speakers
                .iter()
                .find(|speaker| {
                    speaker.kind == crate::ui_model::SpeakerKind::AirPlay
                        && speaker.availability == availability
                        && !speaker.enabled
                })
                .expect("an AirPlay speaker")
                .id
                .clone()
        };
        let open = airplay(crate::ui_model::Availability::Open);
        let asks = airplay(crate::ui_model::Availability::NeedsCode);
        let (sender, receiver) = std::sync::mpsc::channel();
        app.remote.borrow_mut().commands = Some(receiver);
        let send = |id: &str, change| {
            sender
                .send(audiosync_remote::Command::Speaker {
                    id: id.to_owned(),
                    change,
                })
                .expect("sent");
        };
        send(
            &open,
            audiosync_remote::SpeakerChange {
                delay_ms: Some(2100),
                ..Default::default()
            },
        );
        send(
            &asks,
            audiosync_remote::SpeakerChange {
                on: Some(true),
                ..Default::default()
            },
        );
        app.take_remote_commands();
        let state = app.snapshot();
        assert_eq!(state.airplay_field_ms(), Some(2100.0));
        assert!(!state.speaker(&asks).expect("listed").enabled);
    }

    #[test]
    fn the_phone_row_note_of_a_code_asking_speaker_is_the_windows_note() {
        use crate::remote::RowText;
        use crate::ui_model::{Availability, Waiting};
        let app = over_loopback(MockBackend::new());
        let text = super::StringsText(app.strings());
        let mut state = app.snapshot();
        state.running = true;
        let mut speaker = state
            .speakers
            .iter()
            .find(|speaker| speaker.availability == Availability::NeedsCode)
            .expect("a speaker that asks for a code")
            .clone();
        speaker.name = "Den TV".into();
        assert_eq!(text.note(&state, &speaker), "Asks for a code");
        speaker.code_every_time = true;
        assert_eq!(text.note(&state, &speaker), "Asks for a code every time");
        speaker.enabled = true;
        speaker.waiting = Some(Waiting::ForPassword);
        assert_eq!(text.note(&state, &speaker), "Waiting for the password");
        speaker.availability = Availability::Pairing;
        speaker.waiting = Some(Waiting::ForPin);
        assert_eq!(
            text.note(&state, &speaker),
            "Enter the code shown on Den TV"
        );
    }

    #[test]
    fn the_phone_row_note_of_a_cast_speaker_added_by_address_says_so() {
        use crate::remote::RowText;
        let app = over_loopback(MockBackend::new());
        app.update(|b| {
            b.add_cast_address("192.0.2.20").expect("added");
        });
        let state = app.snapshot();
        let speaker = state.speaker("cc:192.0.2.20").expect("listed");
        let text = super::StringsText(app.strings());
        assert_eq!(text.note(&state, speaker), "Added by address");
    }

    // covers: S482
    #[test]
    fn the_phone_row_note_of_a_taken_cast_speaker_says_another_device_uses_it() {
        use crate::remote::RowText;
        use crate::ui_model::Waiting;
        let app = over_loopback(MockBackend::new());
        app.update(|b| {
            b.add_cast_address("192.0.2.21").expect("added");
        });
        let mut state = app.snapshot();
        state.running = true;
        let mut speaker = state.speaker("cc:192.0.2.21").expect("listed").clone();
        speaker.enabled = true;
        speaker.waiting = Some(Waiting::Taken);
        let cast = speaker.cast.as_mut().expect("a Cast speaker");
        cast.state = crate::ui_model::CastState::Playing;
        cast.muted = true;
        let text = super::StringsText(app.strings());
        assert_eq!(text.note(&state, &speaker), "In use by another device");
    }

    // covers: S343
    #[test]
    fn the_phone_row_note_of_a_stereo_pair_names_its_members_or_the_missing_one() {
        use crate::audio::backend::{AirPlayGroup, AirPlayGroupKind};
        use crate::remote::RowText;
        let app = over_loopback(MockBackend::new());
        let text = super::StringsText(app.strings());
        let state = app.snapshot();
        let mut speaker = state
            .speaker("airplay:kitchen")
            .expect("the mock lists Kitchen")
            .clone();
        let mut group = AirPlayGroup {
            kind: AirPlayGroupKind::StereoPair,
            members: vec!["Left".into(), "Right".into()],
            member_ids: Vec::new(),
            missing: Vec::new(),
            missing_ids: Vec::new(),
            incomplete: false,
        };
        speaker.group = Some(group.clone());
        assert_eq!(text.note(&state, &speaker), "Stereo pair: Left and Right");
        group.missing = vec!["Right".into()];
        group.incomplete = true;
        speaker.group = Some(group);
        assert_eq!(text.note(&state, &speaker), "Stereo pair, missing Right");
    }

    /// The mock with a zone of the kitchen and living room speakers and a
    /// preset of the kitchen and desk speakers.
    fn downstairs() -> MockBackend {
        let mut mock = MockBackend::new();
        mock.add_zone(
            "zone:1",
            "Downstairs",
            &["airplay:kitchen", "airplay:living"],
        );
        mock.add_preset("preset:1", "Evening", &["airplay:kitchen", "local:desk"]);
        mock
    }

    // covers: S257, S266
    #[test]
    fn phone_zone_and_preset_commands_apply_without_showing_the_main_window() {
        let app = over_loopback(downstairs());
        let main_shown = app.main.window().is_visible();
        let (sender, receiver) = std::sync::mpsc::channel();
        app.remote.borrow_mut().commands = Some(receiver);
        for command in [
            audiosync_remote::Command::Zone {
                id: "zone:1".into(),
                change: audiosync_remote::ZoneChange {
                    toggle: true,
                    volume: Some(30.0),
                },
            },
            audiosync_remote::Command::Preset {
                id: "preset:1".into(),
            },
        ] {
            sender.send(command).expect("sent");
        }
        app.backend
            .borrow_mut()
            .set_speaker_enabled("airplay:kitchen", false);
        app.take_remote_commands();
        let state = app.snapshot();
        for key in ["airplay:kitchen", "local:desk"] {
            assert!(state.speaker(key).expect("listed").enabled, "{key}");
        }
        assert_eq!(state.zones[0].volume, 30.0);
        assert!(state.presets[0].current);
        assert_eq!(
            app.main.window().is_visible(),
            main_shown,
            "a phone command leaves the main window as it was"
        );
    }

    // covers: S257
    #[test]
    fn a_phone_zone_toggle_or_recall_leaves_a_code_asking_member_off_and_opens_no_pin_dialog() {
        let mut backend = downstairs();
        backend.add_preset("preset:2", "Night", &["airplay:living", "local:desk"]);
        let app = over_loopback(backend);
        app.backend
            .borrow_mut()
            .set_speaker_enabled("airplay:kitchen", false);
        let (sender, receiver) = std::sync::mpsc::channel();
        app.remote.borrow_mut().commands = Some(receiver);
        let zone = audiosync_remote::Command::Zone {
            id: "zone:1".into(),
            change: audiosync_remote::ZoneChange {
                toggle: true,
                volume: None,
            },
        };
        let recall = audiosync_remote::Command::Preset {
            id: "preset:2".into(),
        };
        let left_off = |app: &super::App| {
            let state = app.snapshot();
            !state.speaker("airplay:living").expect("listed").enabled
                && state.pin_prompt.is_none()
                && !app.pin_dialog.is_visible()
        };
        sender.send(zone).expect("sent");
        app.take_remote_commands();
        assert!(app.snapshot().speaker("airplay:kitchen").unwrap().enabled);
        assert!(
            left_off(&app),
            "the zone plays without the member that asks for a code"
        );
        sender.send(recall).expect("sent");
        app.take_remote_commands();
        assert!(app.snapshot().speaker("local:desk").unwrap().enabled);
        assert!(left_off(&app), "the preset plays without it too");

        app.backend.borrow_mut().recall_preset("preset:2");
        app.refresh();
        assert!(
            app.snapshot().pin_prompt.is_some(),
            "a recall at the PC still turns it on and asks for the code"
        );
    }

    // covers: S291
    #[test]
    fn a_phone_volume_step_holds_its_row_as_a_slider_drag_does() {
        let backend = downstairs();
        let editing = backend.volume_editing.clone();
        let app = over_loopback(backend);
        from_phone(
            &app,
            audiosync_remote::Command::Speaker {
                id: "airplay:kitchen".into(),
                change: audiosync_remote::SpeakerChange {
                    volume: Some(30.0),
                    ..Default::default()
                },
            },
        );
        assert_eq!(*editing.borrow(), [("airplay:kitchen".to_owned(), true)]);
        assert_eq!(
            app.snapshot().speaker("airplay:kitchen").unwrap().volume,
            30.0
        );
    }

    /// The App over the real adapter, whose sender lists `speaker`, with the
    /// AirPlay 2 key an earlier run kept for it when `key` is set.
    fn over_airplay(speaker: &Device, key: bool) -> (std::rc::Rc<super::App>, FakeAirPlay) {
        let mut audio = crate::audio::mock::MockBackend::empty();
        audio.connect_output("speakers", "Speakers");
        let fake = FakeAirPlay::new();
        if key {
            fake.set_airplay2(true);
            let mut store = PairingStore::in_memory();
            store.open_airplay2();
            store
                .insert_homekit(&id_of(speaker), homekit(0x33))
                .expect("kept in memory");
            audio.set_airplay_with_pairings(fake.link(), None, store);
        } else {
            audio.set_airplay(fake.link(), None);
        }
        fake.appear(speaker);
        let adapter = AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default());
        let app = app_over(adapter);
        app.poll();
        (app, fake)
    }

    fn from_phone(app: &super::App, command: audiosync_remote::Command) {
        let (sender, receiver) = std::sync::mpsc::channel();
        app.remote.borrow_mut().commands = Some(receiver);
        sender.send(command).expect("sent");
        app.take_remote_commands();
    }

    // covers: S270
    #[test]
    fn a_phone_recall_that_leaves_rock_lets_go_of_it_for_good() {
        use audiosync_core::eq;
        let app = app_over(MockBackend::new());
        app.update(|b| b.set_speaker_enabled("local:desk", true));
        app.save_preset("Flat");
        let eq_window = &app.equalizer();
        let rock = eq::PRESETS.iter().position(|p| p.id == "rock").unwrap() as i32;
        eq_window.invoke_preset_selected(rock);
        eq_window.invoke_save_curve();
        eq_window.invoke_curve_named("Mine".into(), true);
        app.save_preset("Rock");
        eq_window.invoke_preset_selected(rock);
        let ids: Vec<String> = app.snapshot().presets.into_iter().map(|p| p.id).collect();

        from_phone(
            &app,
            audiosync_remote::Command::Preset { id: ids[0].clone() },
        );
        assert_eq!(app.ui.borrow().chosen_curve, None, "left");
        from_phone(
            &app,
            audiosync_remote::Command::Preset { id: ids[1].clone() },
        );
        assert_eq!(
            eq_window.get_preset_index(),
            eq::PRESETS.len() as i32,
            "back on Rock's gains, the saved curve shows, not the forgotten pick"
        );
    }

    fn switch_on(id: &str) -> audiosync_remote::Command {
        audiosync_remote::Command::Speaker {
            id: id.to_owned(),
            change: audiosync_remote::SpeakerChange {
                on: Some(true),
                ..Default::default()
            },
        }
    }

    /// `id`, turned down by the speaker during a phone's switch-on, is off
    /// with a notice; no prompt opens and no pairing starts.
    fn assert_off_without_asking(app: &super::App, fake: &FakeAirPlay, id: &str) {
        let calls = fake.take_calls();
        assert!(
            !calls
                .iter()
                .any(|call| matches!(call, Call::StartPairing(_))),
            "{calls:?}"
        );
        let state = app.snapshot();
        assert_eq!(state.password_prompt, None);
        assert!(!app.password_dialog.is_visible());
        assert_eq!(state.pin_prompt, None);
        assert!(!app.pin_dialog.is_visible());
        assert!(!state.speaker(id).expect("listed").enabled);
        assert!(
            state
                .notices
                .iter()
                .any(|notice| matches!(notice.message, NoticeMessage::AirPlayCantPlay { .. })),
            "{:?}",
            state.notices
        );
    }

    // covers: S257
    #[test]
    fn a_phone_switch_on_whose_stored_key_is_turned_down_opens_no_pin_dialog() {
        let loft = airplay2_tv(9, "Loft");
        let (app, fake) = over_airplay(&loft, true);
        let id = format!("ap:{}", id_of(&loft));
        from_phone(&app, switch_on(&id));
        fake.fail(&loft, ErrorKind::PairingRequired);
        app.poll();
        assert_off_without_asking(&app, &fake, &id);
    }

    // covers: S257
    #[test]
    fn a_phone_zone_toggle_whose_member_turns_its_stored_key_down_opens_no_pin_dialog() {
        let loft = airplay2_tv(9, "Loft");
        let (app, fake) = over_airplay(&loft, true);
        let id = format!("ap:{}", id_of(&loft));
        app.backend.borrow_mut().new_zone_with(&id, "Upstairs");
        let zone = app.snapshot().zones[0].id.clone();
        from_phone(
            &app,
            audiosync_remote::Command::Zone {
                id: zone,
                change: audiosync_remote::ZoneChange {
                    toggle: true,
                    volume: None,
                },
            },
        );
        fake.fail(&loft, ErrorKind::PairingRequired);
        app.poll();
        assert_off_without_asking(&app, &fake, &id);
    }

    // covers: S257
    #[test]
    fn a_phone_recall_whose_member_turns_its_stored_key_down_opens_no_pin_dialog() {
        let loft = airplay2_tv(9, "Loft");
        let (app, fake) = over_airplay(&loft, true);
        let id = format!("ap:{}", id_of(&loft));
        app.backend.borrow_mut().set_speaker_enabled(&id, true);
        fake.state(&loft, AirPlayState::Playing);
        app.poll();
        app.backend
            .borrow_mut()
            .save_preset("Night")
            .expect("saved");
        app.backend.borrow_mut().set_speaker_enabled(&id, false);
        app.poll();
        let preset = app.snapshot().presets[0].id.clone();
        from_phone(&app, audiosync_remote::Command::Preset { id: preset });
        fake.fail(&loft, ErrorKind::PairingRequired);
        app.poll();
        assert_off_without_asking(&app, &fake, &id);
    }

    // covers: S257
    #[test]
    fn a_phone_switch_on_whose_password_is_turned_down_opens_no_password_dialog() {
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let (app, fake) = over_airplay(&kitchen, false);
        let id = format!("ap:{}", id_of(&kitchen));
        app.backend.borrow_mut().set_speaker_enabled(&id, true);
        fake.fail(&kitchen, ErrorKind::PasswordRequired);
        app.poll();
        app.backend.borrow_mut().submit_password(&id, "hunter2");
        fake.state(&kitchen, AirPlayState::Playing);
        app.poll();
        app.backend.borrow_mut().set_speaker_enabled(&id, false);
        app.poll();

        from_phone(&app, switch_on(&id));
        fake.fail(&kitchen, ErrorKind::WrongPassword);
        app.poll();
        assert_off_without_asking(&app, &fake, &id);
    }

    struct FakeProfiles(std::sync::Mutex<Vec<Category>>);

    impl ProfileSource for FakeProfiles {
        fn connected(&self) -> Option<Vec<Category>> {
            Some(self.0.lock().unwrap().clone())
        }

        fn lan_address(&self) -> Option<Ipv4Addr> {
            Some(Ipv4Addr::new(198, 51, 100, 9))
        }

        fn local_name(&self) -> Option<String> {
            Some("Announced-2".to_owned())
        }
    }

    // covers: S428
    #[test]
    fn the_window_shows_the_local_name_the_network_thread_read() {
        let app = over_loopback(MockBackend::new());
        app.remote.borrow_mut().profiles =
            Some(Arc::new(FakeProfiles(std::sync::Mutex::new(Vec::new()))));
        let port = free_port();
        app.ui.borrow_mut().remote.port = port;
        app.main.invoke_remote_requested();
        app.remote_window().invoke_remote_toggled(true);
        let wanted = crate::remote::local_url("announced-2", port);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.remote_window().get_local_address() != wanted.as_str() {
            assert!(std::time::Instant::now() < deadline, "no reading");
            std::thread::sleep(std::time::Duration::from_millis(5));
            app.poll_remote();
        }
    }

    #[test]
    fn the_window_shows_the_address_the_profile_thread_read() {
        let app = over_loopback(MockBackend::new());
        app.remote.borrow_mut().profiles =
            Some(Arc::new(FakeProfiles(std::sync::Mutex::new(Vec::new()))));
        let port = free_port();
        app.ui.borrow_mut().remote.port = port;
        app.main.invoke_remote_requested();
        app.remote_window().invoke_remote_toggled(true);
        // The UI thread's own lookup would give 192.0.2.7 here, or the CI runner's address.
        let wanted = crate::remote::ip_url(Ipv4Addr::new(198, 51, 100, 9), port);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.remote_window().get_ip_address() != wanted.as_str() {
            assert!(std::time::Instant::now() < deadline, "no reading");
            std::thread::sleep(std::time::Duration::from_millis(5));
            app.poll_remote();
        }
    }

    fn public_notices(app: &super::App) -> usize {
        app.snapshot()
            .notices
            .iter()
            .filter(|notice| notice.message == NoticeMessage::RemoteOnPublicNetwork)
            .count()
    }

    /// Polls until the window's Public line reads `public`.
    fn poll_until_public(app: &super::App, public: bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            app.poll_remote();
            if app.remote_window().get_public_network() == public {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "no reading");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    // covers: S390
    #[test]
    fn a_public_network_shows_in_the_window_and_as_a_notice_until_dismissed() {
        let app = over_loopback(MockBackend::new());
        let fake = Arc::new(FakeProfiles(std::sync::Mutex::new(vec![
            Category::Private,
            Category::Public,
        ])));
        app.remote.borrow_mut().profiles = Some(fake.clone());
        app.ui.borrow_mut().remote.port = free_port();
        app.main.invoke_remote_requested();
        app.remote_window().invoke_remote_toggled(true);
        poll_until_public(&app, true);
        assert_eq!(public_notices(&app), 1);

        hold_clock();
        app.main
            .invoke_notice_dismissed(super::REMOTE_PUBLIC_NOTICE_ID as i32);
        let_notice_close();
        assert_eq!(public_notices(&app), 0, "dismissed");
        assert!(
            app.remote_window().get_public_network(),
            "the window still says so"
        );

        *fake.0.lock().unwrap() = vec![Category::Private];
        poll_until_public(&app, false);
        *fake.0.lock().unwrap() = vec![Category::Public];
        poll_until_public(&app, true);
        assert_eq!(public_notices(&app), 1, "back on a Public network");

        app.remote_window().invoke_remote_toggled(false);
        assert_eq!(public_notices(&app), 0, "the remote is off");
        assert!(!app.remote_window().get_public_network());
    }

    #[test]
    fn without_a_usable_name_the_qr_code_has_the_ip_address_and_says_so() {
        use i_slint_backend_testing::ElementHandle;
        let app = over_loopback(MockBackend::new());
        let mut port = free_port();
        // Another process takes the port in between, as parallel test runs do.
        let _taken = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).expect("the port");
        app.ui.borrow_mut().remote.port = port;
        app.remote.borrow_mut().host = None;
        app.main.invoke_remote_requested();
        let window = &app.remote_window();
        window.invoke_remote_toggled(true);
        while app.remote.borrow().problem == Some(super::Problem::Port { in_use: true }) {
            window.invoke_remote_toggled(false);
            port = free_port();
            app.ui.borrow_mut().remote.port = port;
            window.invoke_remote_toggled(true);
        }
        draw_frames();
        assert!(window.get_listening());
        // CI sets AUDIOSYNC_LAN_TESTS, so there it is the runner's own address, not 192.0.2.7.
        let lan = crate::remote::lan_address().expect("a private IPv4 address");
        let address = crate::remote::ip_url(lan, port);
        let drawn = app
            .remote
            .borrow()
            .qr
            .as_ref()
            .map(|(text, _)| text.clone());
        assert_eq!(drawn.as_deref(), Some(address.as_str()));
        let label = app.strings().invoke_remote_qr_label(address.into());
        assert!(
            ElementHandle::find_by_accessible_label(window, label.as_str())
                .next()
                .is_some(),
            "{label}"
        );
    }

    #[test]
    fn the_port_row_shows_while_the_remote_is_on_and_the_http_note_always() {
        use i_slint_backend_testing::ElementHandle;
        let app = over_loopback(MockBackend::new());
        app.ui.borrow_mut().remote.port = free_port();
        app.main.invoke_remote_requested();
        draw_frames();
        let window = &app.remote_window();
        let has = |text: &str| {
            ElementHandle::find_by_accessible_label(window, text)
                .next()
                .is_some()
        };
        let use_port = app.strings().get_remote_use_port();
        let note = app.strings().get_remote_http_note();
        assert!(!has(use_port.as_str()), "off: no port row");
        assert!(has(note.as_str()), "off: the note");

        window.invoke_remote_toggled(true);
        // Tall enough that the note isn't scrolled out of view (draw_frames
        // would size it back).
        window
            .window()
            .set_size(slint::LogicalSize::new(460.0, 2000.0));
        assert!(window.get_listening());
        assert!(has(use_port.as_str()), "on: the port row");
        assert!(has(note.as_str()), "on: the note");
    }
}
