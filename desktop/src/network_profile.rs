//! Whether this PC is on a network Windows marks Public, such as a cafe or
//! hotel Wi-Fi, where anyone on the network can reach the web remote's
//! pairing page. The server listens on every address, so a single connected
//! Public network is enough for the warning.

use std::net::Ipv4Addr;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A network's profile, as Windows' Network List Manager names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "only Windows reports a network's profile")
)]
pub enum Category {
    Public,
    Private,
    Domain,
}

/// Whether the notes that no speaker was found also suggest setting the
/// network to Private: only while a connected network is Public, where a
/// firewall that allows AudioSync on Private networks alone keeps the
/// speakers' answers out.
pub fn suggests_private(connected: &[Category]) -> bool {
    connected.contains(&Category::Public)
}

/// Where the profiles come from: Windows, or a fake in the tests. Linux has
/// none, only the address and the name.
pub trait ProfileSource: Send + Sync {
    /// The categories of the networks this PC is connected to; `None` when
    /// Windows didn't answer.
    fn connected(&self) -> Option<Vec<Category>>;

    /// The address the web remote window shows (S428); none from a fake
    /// that doesn't give one.
    fn lan_address(&self) -> Option<Ipv4Addr> {
        None
    }

    /// The name another program on this computer announces it under, as
    /// `<name>.local` (S428); none where the computer's own name is it.
    fn local_name(&self) -> Option<String> {
        None
    }
}

/// The warning while the web remote listens: whether a connected network is
/// Public, and whether its notice shows. A dismissed notice stays away until
/// no connected network is Public any more, or the remote starts again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PublicNetworkWarning {
    public: bool,
    dismissed: bool,
}

impl PublicNetworkWarning {
    /// Takes a reading; one Windows didn't answer keeps the last. Returns
    /// whether anything the windows show changed.
    pub fn read(&mut self, reading: Option<&[Category]>) -> bool {
        let Some(categories) = reading else {
            return false;
        };
        let before = *self;
        self.public = categories.contains(&Category::Public);
        if !self.public {
            self.dismissed = false;
        }
        before != *self
    }

    pub fn public(self) -> bool {
        self.public
    }

    pub fn notice(self) -> bool {
        self.public && !self.dismissed
    }

    /// Hides the notice; returns whether it was showing.
    pub fn dismiss(&mut self) -> bool {
        let showing = self.notice();
        self.dismissed |= showing;
        showing
    }
}

/// Reads a [`ProfileSource`] on a thread of its own, at once and then every
/// `every`, until this value is dropped.
pub struct Watch {
    readings: mpsc::Receiver<Option<Vec<Category>>>,
    address: Arc<Mutex<Option<Ipv4Addr>>>,
    local_name: Arc<Mutex<Option<String>>>,
    _stop: mpsc::Sender<()>,
}

impl Watch {
    pub fn start(source: Arc<dyn ProfileSource>, every: Duration) -> Watch {
        let (reading_sender, readings) = mpsc::channel();
        let (stop, stopped) = mpsc::channel::<()>();
        let address = Arc::new(Mutex::new(None));
        let read_address = Arc::clone(&address);
        let local_name = Arc::new(Mutex::new(None));
        let read_name = Arc::clone(&local_name);
        // The thread isn't joined: a reading may take a moment, and it ends
        // by itself at its next send or wait once this value is gone. Without
        // the thread no reading comes, and the warning never shows.
        let _ = std::thread::Builder::new()
            .name("network profiles".to_owned())
            .spawn(move || {
                loop {
                    let lan_address = source.lan_address();
                    *read_address.lock().unwrap_or_else(|e| e.into_inner()) = lan_address;
                    if let Some(name) = source.local_name() {
                        *read_name.lock().unwrap_or_else(|e| e.into_inner()) = Some(name);
                    }
                    if reading_sender.send(source.connected()).is_err() {
                        return;
                    }
                    if !matches!(stopped.recv_timeout(every), Err(RecvTimeoutError::Timeout)) {
                        return;
                    }
                }
            });
        Watch {
            readings,
            address,
            local_name,
            _stop: stop,
        }
    }

    /// The newest reading since the last call, if one came.
    pub fn latest(&self) -> Option<Option<Vec<Category>>> {
        self.readings.try_iter().last()
    }

    /// The newest address the thread read; `None` before its first reading.
    pub fn lan_address(&self) -> Option<Ipv4Addr> {
        *self.address.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The last name [`ProfileSource::local_name`] gave.
    pub fn local_name(&self) -> Option<String> {
        self.local_name
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Linux's address at home and the name Avahi announces.
#[cfg(target_os = "linux")]
#[cfg_attr(test, allow(dead_code))]
pub struct HomeNetwork;

#[cfg(target_os = "linux")]
impl ProfileSource for HomeNetwork {
    fn connected(&self) -> Option<Vec<Category>> {
        Some(Vec::new())
    }

    fn lan_address(&self) -> Option<Ipv4Addr> {
        crate::remote::lan_address()
    }

    fn local_name(&self) -> Option<String> {
        let bus = zbus::blocking::connection::Builder::system()
            .and_then(|builder| builder.method_timeout(Duration::from_secs(2)).build())
            .ok()?;
        avahi_host_name(&bus)
    }
}

/// The host name Avahi announces. The question goes to the program that owns
/// Avahi's name, since one sent to the name would start an Avahi that is off.
#[cfg(target_os = "linux")]
fn avahi_host_name(bus: &zbus::blocking::Connection) -> Option<String> {
    let owner = zbus::blocking::fdo::DBusProxy::new(bus)
        .ok()?
        .get_name_owner("org.freedesktop.Avahi".try_into().ok()?)
        .ok()?;
    let reply = bus.call_method(
        Some(owner),
        "/",
        Some("org.freedesktop.Avahi.Server"),
        "GetHostName",
        &(),
    );
    reply.ok()?.body().deserialize().ok()
}

/// Windows' Network List Manager.
#[cfg(windows)]
pub struct NetworkList;

#[cfg(windows)]
impl ProfileSource for NetworkList {
    fn connected(&self) -> Option<Vec<Category>> {
        APARTMENT.with(|_| ());
        connected_categories()
    }

    fn lan_address(&self) -> Option<Ipv4Addr> {
        crate::remote::lan_address()
    }
}

#[cfg(windows)]
thread_local! {
    /// COM for the thread that reads, from its first reading until it ends.
    static APARTMENT: Apartment = Apartment::enter();
}

/// COM in the multithreaded apartment while this lives; a thread already in
/// another apartment keeps it, and COM works there too.
#[cfg(windows)]
struct Apartment {
    initialized: bool,
}

#[cfg(windows)]
impl Apartment {
    fn enter() -> Apartment {
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

        // SAFETY: initializes COM for this thread only; Drop balances it on
        // the same thread.
        let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        Apartment { initialized }
    }
}

#[cfg(windows)]
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: balances this thread's successful CoInitializeEx; each
            // reading released its COM objects before it returned.
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

#[cfg(windows)]
fn connected_categories() -> Option<Vec<Category>> {
    use windows::Win32::Networking::NetworkListManager::{
        INetworkListManager, NLM_ENUM_NETWORK_CONNECTED, NLM_NETWORK_CATEGORY_DOMAIN_AUTHENTICATED,
        NLM_NETWORK_CATEGORY_PRIVATE, NetworkListManager,
    };
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};

    // SAFETY: plain COM calls on interfaces this function owns.
    unsafe {
        let manager: INetworkListManager =
            CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL).ok()?;
        let networks = manager.GetNetworks(NLM_ENUM_NETWORK_CONNECTED).ok()?;
        let mut categories = Vec::new();
        loop {
            let mut slot = [None];
            let mut fetched = 0u32;
            networks.Next(&mut slot, Some(&mut fetched)).ok()?;
            let [Some(network)] = slot else {
                break;
            };
            if fetched == 0 {
                break;
            }
            categories.push(match network.GetCategory().ok()? {
                NLM_NETWORK_CATEGORY_PRIVATE => Category::Private,
                NLM_NETWORK_CATEGORY_DOMAIN_AUTHENTICATED => Category::Domain,
                // Public, or a category newer than this code: warn rather than not.
                _ => Category::Public,
            });
        }
        Some(categories)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Instant;

    use Category::{Domain, Private, Public};

    struct Fake(Mutex<Option<Vec<Category>>>);

    impl ProfileSource for Fake {
        fn connected(&self) -> Option<Vec<Category>> {
            self.0.lock().unwrap().clone()
        }
    }

    #[cfg(target_os = "linux")]
    struct FakeAvahi;

    #[cfg(target_os = "linux")]
    #[zbus::interface(name = "org.freedesktop.Avahi.Server")]
    impl FakeAvahi {
        fn get_host_name(&self) -> String {
            "kitchen-2".to_owned()
        }
    }

    // On the session bus of dbus-run-session, where no real Avahi is.
    // covers: S428
    #[cfg(target_os = "linux")]
    #[test]
    fn the_name_avahi_announces_is_read_and_none_without_avahi() {
        let session = || {
            zbus::blocking::connection::Builder::session()
                .expect("a session bus: run the tests under dbus-run-session")
        };
        let bus = session().build().expect("connected");
        assert_eq!(avahi_host_name(&bus), None);
        let _avahi = session()
            .name("org.freedesktop.Avahi")
            .unwrap()
            .serve_at("/", FakeAvahi)
            .unwrap()
            .build()
            .expect("the fake Avahi is on the bus");
        assert_eq!(avahi_host_name(&bus).as_deref(), Some("kitchen-2"));
    }

    // covers: S390
    #[test]
    fn any_connected_public_network_warns() {
        let mut warning = PublicNetworkWarning::default();
        assert!(!warning.notice());
        assert!(!warning.read(Some(&[Private, Domain])));
        assert!(!warning.public());
        assert!(
            warning.read(Some(&[Private, Public])),
            "Wi-Fi Public, Ethernet Private"
        );
        assert!(warning.public() && warning.notice());
        assert!(
            !warning.read(Some(&[Public])),
            "still Public: nothing changes"
        );
        assert!(warning.read(Some(&[])), "disconnected");
        assert!(!warning.public() && !warning.notice());
    }

    // covers: S391
    #[test]
    fn only_a_public_network_suggests_private() {
        assert!(suggests_private(&[Private, Public]));
        assert!(!suggests_private(&[Private, Domain]));
        assert!(!suggests_private(&[]));
    }

    // covers: S390
    #[test]
    fn a_reading_windows_didnt_answer_keeps_the_last() {
        let mut warning = PublicNetworkWarning::default();
        warning.read(Some(&[Public]));
        assert!(!warning.read(None));
        assert!(warning.notice());
    }

    // covers: S390
    #[test]
    fn a_dismissed_notice_comes_back_only_after_a_non_public_reading() {
        let mut warning = PublicNetworkWarning::default();
        assert!(!warning.dismiss(), "nothing showed");
        warning.read(Some(&[Public]));
        assert!(
            warning.notice(),
            "a dismissal before the network was Public doesn't count"
        );

        let mut warning = PublicNetworkWarning::default();
        warning.read(Some(&[Public]));
        assert!(warning.dismiss());
        assert!(!warning.notice());
        assert!(warning.public(), "the remote window still says so");
        assert!(
            !warning.read(Some(&[Public])),
            "the same network: it stays away"
        );
        assert!(!warning.read(None));
        assert!(!warning.notice());
        assert!(warning.read(Some(&[Private])));
        assert!(warning.read(Some(&[Public])), "a Public network again");
        assert!(warning.notice());
    }

    // covers: S390
    #[test]
    fn the_watch_reads_at_once_and_again_until_dropped() {
        let fake = Arc::new(Fake(Mutex::new(Some(vec![Private]))));
        let source: Arc<dyn ProfileSource> = fake.clone();
        let watch = Watch::start(source, Duration::from_millis(10));
        let wait_for = |wanted: &[Category]| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(Some(reading)) = watch.latest()
                    && reading == wanted
                {
                    return;
                }
                assert!(Instant::now() < deadline, "no reading of {wanted:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait_for(&[Private]);
        *fake.0.lock().unwrap() = Some(vec![Public]);
        wait_for(&[Public]);
        drop(watch);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&fake) > 1 {
            assert!(Instant::now() < deadline, "the thread ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Gives its name at the first reading only.
    struct NamedOnce(Mutex<Option<String>>);

    impl ProfileSource for NamedOnce {
        fn connected(&self) -> Option<Vec<Category>> {
            Some(Vec::new())
        }

        fn local_name(&self) -> Option<String> {
            self.0.lock().unwrap().take()
        }
    }

    // covers: S428
    #[test]
    fn a_reading_without_a_name_keeps_the_last_one() {
        let source = Arc::new(NamedOnce(Mutex::new(Some("kitchen-2".to_owned()))));
        let watch = Watch::start(source, Duration::from_millis(10));
        for _ in 0..2 {
            let read = watch.readings.recv_timeout(Duration::from_secs(5));
            assert!(read.is_ok(), "the thread reads");
        }
        assert_eq!(watch.local_name().as_deref(), Some("kitchen-2"));
    }

    // covers: S390
    #[cfg(windows)]
    #[test]
    fn windows_answers_with_the_connected_networks() {
        assert!(NetworkList.connected().is_some());
    }
}
