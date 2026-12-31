use std::sync::{Arc, Mutex};

use recorders_core::async_trait;
use zbus::{Connection, fdo, interface};

use super::*;
use crate::{dbus::pair, hotspot::switcher::Switcher, lock};

const WIFI: &str = "/devices/1";
const WIRED: &str = "/devices/2";
const POINT: &str = "/points/2";
const OLD: &str = "/active/1";
const RECORDER: &str = "/active/2";
const CAFE: &str = "/active/3";
const OLD_UUID: &str = "11111111-1111-4111-8111-111111111111";
const CAFE_UUID: &str = "33333333-3333-4333-8333-333333333333";
const SSID: &str = "Synthetic Recorder";
const PASSWORD: &str = "test-only-password";

type Settings = HashMap<String, HashMap<String, OwnedVariant>>;

/// A simulated NetworkManager with one Wi-Fi adapter.
#[derive(Clone)]
struct Daemon(Arc<State>);

struct State {
    log: Mutex<Vec<String>>,
    /// The path, the state, and the UUID of each connection.
    active: Mutex<Vec<(&'static str, u32, String)>>,
    profiles: Mutex<Vec<(&'static str, String)>>,
    added: Mutex<Option<(Settings, HashMap<String, OwnedVariant>)>>,
    /// The recorder's network appears after this many looks.
    looks: Mutex<u32>,
    /// What the recorder's connection becomes.
    outcome: Mutex<u32>,
    denied: Mutex<bool>,
    servers: Mutex<Vec<Connection>>,
}

impl Daemon {
    fn new(connected: bool) -> Self {
        let active = connected.then(|| (OLD, ACTIVATED, OLD_UUID.to_owned()));
        Self(Arc::new(State {
            log: Mutex::default(),
            active: Mutex::new(active.into_iter().collect()),
            profiles: Mutex::new(vec![("/profiles/1", OLD_UUID.into())]),
            added: Mutex::default(),
            looks: Mutex::new(1),
            outcome: Mutex::new(ACTIVATED),
            denied: Mutex::new(false),
            servers: Mutex::default(),
        }))
    }

    fn note(&self, what: impl Into<String>) {
        lock(&self.0.log).push(what.into());
    }

    fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut lock(&self.0.log))
    }

    fn current(&self) -> Option<String> {
        lock(&self.0.active).last().map(|(_, _, uuid)| uuid.clone())
    }

    fn switcher(&self, directory: &tempfile::TempDir) -> Switcher<NetworkManager<Self>> {
        let system = NetworkManager {
            bus: self.clone(),
            held: None,
            moved: false,
        };
        Switcher::new(Some(directory.path().into()), system)
    }
}

fn path(path: &str) -> OwnedObjectPath {
    path.try_into().unwrap()
}

fn text(settings: &HashMap<String, OwnedVariant>, name: &str) -> String {
    settings[name].clone().try_into().unwrap()
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.NetworkManager")]
enum Refusal {
    #[zbus(error)]
    ZBus(zbus::Error),
    PermissionDenied(String),
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.NetworkManager.Settings")]
enum Missing {
    #[zbus(error)]
    ZBus(zbus::Error),
    InvalidConnection(String),
}

struct Root(Daemon);

#[interface(name = "org.freedesktop.NetworkManager")]
impl Root {
    fn get_devices(&self) -> Vec<OwnedObjectPath> {
        vec![path(WIRED), path(WIFI)]
    }

    fn get_device_by_ip_iface(&self, name: String) -> OwnedObjectPath {
        assert_eq!(name, "wlan0");
        path(WIFI)
    }

    #[zbus(property)]
    fn active_connections(&self) -> Vec<OwnedObjectPath> {
        lock(&self.0.0.active)
            .iter()
            .map(|(active, ..)| path(active))
            .collect()
    }

    fn add_and_activate_connection2(
        &self,
        settings: Settings,
        device: OwnedObjectPath,
        point: OwnedObjectPath,
        options: HashMap<String, OwnedVariant>,
    ) -> Result<
        (
            OwnedObjectPath,
            OwnedObjectPath,
            HashMap<String, OwnedVariant>,
        ),
        Refusal,
    > {
        assert_eq!((device.as_str(), point.as_str()), (WIFI, POINT));
        if *lock(&self.0.0.denied) {
            return Err(Refusal::PermissionDenied("synthetic".into()));
        }
        self.0.note("add");
        let uuid = text(&settings["connection"], "uuid");
        *lock(&self.0.0.added) = Some((settings, options));
        lock(&self.0.0.profiles).push(("/profiles/2", uuid.clone()));
        let outcome = *lock(&self.0.0.outcome);
        *lock(&self.0.0.active) = vec![(RECORDER, outcome, uuid)];
        Ok((path("/profiles/2"), path(RECORDER), HashMap::new()))
    }

    fn activate_connection(
        &self,
        profile: OwnedObjectPath,
        device: OwnedObjectPath,
        _point: OwnedObjectPath,
    ) -> OwnedObjectPath {
        assert_eq!(device.as_str(), WIFI);
        self.0.note(format!("activate {}", profile.as_str()));
        *lock(&self.0.0.active) = vec![(OLD, ACTIVATED, OLD_UUID.into())];
        path(OLD)
    }
}

struct Device {
    daemon: Daemon,
    kind: u32,
}

#[interface(name = "org.freedesktop.NetworkManager.Device")]
impl Device {
    #[zbus(property)]
    fn device_type(&self) -> u32 {
        self.kind
    }

    #[zbus(property)]
    fn state(&self) -> u32 {
        match lock(&self.daemon.0.active).last() {
            None => DEVICE_DISCONNECTED,
            Some((_, ACTIVATED, _)) => DEVICE_ACTIVATED,
            Some(_) => 50,
        }
    }

    #[zbus(property)]
    fn interface(&self) -> String {
        "wlan0".into()
    }

    #[zbus(property)]
    fn active_connection(&self) -> OwnedObjectPath {
        let active = lock(&self.daemon.0.active);
        path(active.last().map_or("/", |(active, ..)| active))
    }
}

struct Wireless(Daemon);

#[interface(name = "org.freedesktop.NetworkManager.Device.Wireless")]
impl Wireless {
    fn request_scan(&self, options: HashMap<String, OwnedVariant>) {
        let wanted: Vec<Vec<u8>> = options["ssids"].clone().try_into().unwrap();
        assert_eq!(wanted, [SSID.as_bytes()]);
    }

    fn get_all_access_points(&self) -> Vec<OwnedObjectPath> {
        let mut looks = lock(&self.0.0.looks);
        if *looks > 0 {
            *looks -= 1;
            return vec![path("/points/1")];
        }
        vec![path("/points/1"), path(POINT)]
    }
}

struct Point(&'static str);

#[interface(name = "org.freedesktop.NetworkManager.AccessPoint")]
impl Point {
    #[zbus(property)]
    fn ssid(&self) -> Vec<u8> {
        self.0.into()
    }
}

struct Active(Daemon, &'static str);

impl Active {
    fn find(&self) -> fdo::Result<(u32, String)> {
        lock(&self.0.0.active)
            .iter()
            .find(|(active, ..)| *active == self.1)
            .map(|(_, state, uuid)| (*state, uuid.clone()))
            .ok_or_else(|| fdo::Error::UnknownObject(self.1.into()))
    }
}

#[interface(name = "org.freedesktop.NetworkManager.Connection.Active")]
impl Active {
    #[zbus(property)]
    fn uuid(&self) -> fdo::Result<String> {
        Ok(self.find()?.1)
    }

    #[zbus(property)]
    fn state(&self) -> fdo::Result<u32> {
        Ok(self.find()?.0)
    }

    #[zbus(property)]
    fn devices(&self) -> Vec<OwnedObjectPath> {
        vec![path(WIFI)]
    }
}

struct Profiles(Daemon);

#[interface(name = "org.freedesktop.NetworkManager.Settings")]
impl Profiles {
    fn get_connection_by_uuid(&self, uuid: String) -> Result<OwnedObjectPath, Missing> {
        lock(&self.0.0.profiles)
            .iter()
            .find(|(_, saved)| *saved == uuid)
            .map(|(profile, _)| path(profile))
            .ok_or(Missing::InvalidConnection(uuid))
    }
}

struct Profile(Daemon);

#[interface(name = "org.freedesktop.NetworkManager.Settings.Connection")]
impl Profile {
    fn delete(&self) {
        self.0.note("delete");
        lock(&self.0.0.profiles).retain(|(profile, _)| *profile != "/profiles/2");
        lock(&self.0.0.active).retain(|(active, ..)| *active != RECORDER);
    }
}

#[async_trait]
impl Bus for Daemon {
    async fn connect(&self) -> zbus::Result<Connection> {
        let device = |kind| Device {
            daemon: self.clone(),
            kind,
        };
        let (client, server) = pair(|server| {
            server
                .serve_at(ROOT, Root(self.clone()))
                .serve_at(WIFI, device(2))
                .serve_at(WIRED, device(1))
                .serve_at(WIFI, Wireless(self.clone()))
                .serve_at("/points/1", Point("Neighbor"))
                .serve_at(POINT, Point(SSID))
                .serve_at(OLD, Active(self.clone(), OLD))
                .serve_at(RECORDER, Active(self.clone(), RECORDER))
                .serve_at(CAFE, Active(self.clone(), CAFE))
                .serve_at(SETTINGS_PATH, Profiles(self.clone()))
                .serve_at("/profiles/2", Profile(self.clone()))
        })
        .await?;
        lock(&self.0.servers).push(server);
        Ok(client)
    }
}

fn join(switcher: &mut Switcher<NetworkManager<Daemon>>) -> Result<(), PlatformError> {
    switcher.join(SSID.into(), PASSWORD, &|| false)
}

fn folder() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[test]
fn joins_with_a_temporary_profile_and_returns_to_the_earlier_one() {
    let (daemon, dir) = (Daemon::new(true), folder());
    let mut switcher = daemon.switcher(&dir);
    join(&mut switcher).unwrap();

    let (settings, options) = lock(&daemon.0.added).take().unwrap();
    assert_eq!(text(&options, "persist"), "volatile");
    // NetworkManager then ends the connection when this process dies.
    assert_eq!(text(&options, "bind-activation"), "dbus-client");
    let connection = &settings["connection"];
    assert_eq!(bool::try_from(connection["autoconnect"].clone()), Ok(false));
    let users: Vec<String> = connection["permissions"].clone().try_into().unwrap();
    assert_eq!(users, [format!("user:{}:", user_name().unwrap())]);
    let ssid: Vec<u8> = settings["802-11-wireless"]["ssid"]
        .clone()
        .try_into()
        .unwrap();
    assert_eq!(ssid, SSID.as_bytes());
    let security = &settings["802-11-wireless-security"];
    assert_eq!(text(security, "psk"), PASSWORD);
    // The internet stays on another adapter.
    let never_default = settings["ipv4"]["never-default"].clone();
    assert_eq!(bool::try_from(never_default), Ok(true));

    switcher.leave().unwrap();
    assert_eq!(daemon.take_log(), ["add", "delete", "activate /profiles/1"]);
    assert_eq!(daemon.current().as_deref(), Some(OLD_UUID));
}

#[test]
fn an_adapter_that_was_idle_becomes_idle_again() {
    let (daemon, dir) = (Daemon::new(false), folder());
    let mut switcher = daemon.switcher(&dir);
    join(&mut switcher).unwrap();
    switcher.leave().unwrap();
    assert_eq!(daemon.take_log(), ["add", "delete"]);
    assert_eq!(daemon.current(), None);
}

#[test]
fn keeps_a_network_that_the_user_is_on_or_on_the_way_to() {
    for state in [ACTIVATING, ACTIVATED] {
        let (daemon, dir) = (Daemon::new(true), folder());
        let mut switcher = daemon.switcher(&dir);
        join(&mut switcher).unwrap();
        // NetworkManager lists the new connection before the old one is gone.
        lock(&daemon.0.active).push((CAFE, state, CAFE_UUID.into()));
        switcher.leave().unwrap();
        assert_eq!(daemon.take_log(), ["add", "delete"]);
        assert_eq!(daemon.current().as_deref(), Some(CAFE_UUID));
    }
}

#[test]
fn an_adapter_that_is_connecting_is_not_taken_over() {
    let (daemon, dir) = (Daemon::new(true), folder());
    lock(&daemon.0.active)[0].1 = ACTIVATING;
    let refused = join(&mut daemon.switcher(&dir));
    assert!(matches!(
        refused,
        Err(PlatformError::PermissionDenied { .. })
    ));
    assert!(daemon.take_log().is_empty());
}

#[test]
fn a_failed_activation_and_a_refusal_return_to_the_earlier_network() {
    let (daemon, dir) = (Daemon::new(true), folder());
    let mut switcher = daemon.switcher(&dir);
    *lock(&daemon.0.outcome) = 4;
    let result = join(&mut switcher);
    assert!(
        matches!(result, Err(PlatformError::Failed { .. })),
        "{result:?}"
    );
    assert_eq!(daemon.take_log(), ["add", "delete", "activate /profiles/1"]);

    *lock(&daemon.0.denied) = true;
    let result = join(&mut switcher);
    assert!(
        matches!(result, Err(PlatformError::PermissionDenied { .. })),
        "{result:?}"
    );
    // Nothing changed, so there is nothing to delete and nothing to activate.
    assert!(daemon.take_log().is_empty());
}

#[test]
fn recovery_after_a_crash_works_when_the_daemon_already_cleaned_up() {
    let (daemon, dir) = (Daemon::new(true), folder());
    let mut crashed = daemon.switcher(&dir);
    join(&mut crashed).unwrap();
    // The process ends here: its lock is free, and NetworkManager removes the
    // connection and the volatile profile.
    crashed.forget();
    lock(&daemon.0.active).clear();
    lock(&daemon.0.profiles).retain(|(profile, _)| *profile == "/profiles/1");
    daemon.take_log();

    daemon.switcher(&dir).recover().unwrap();
    assert_eq!(daemon.take_log(), ["activate /profiles/1"]);
    daemon.switcher(&dir).recover().unwrap();
    assert!(daemon.take_log().is_empty());
}

/// NetworkManager, which starts to reconnect the earlier network by itself as
/// soon as the recorder's connection is gone.
struct Autoconnects(NetworkManager<Daemon>, Daemon);

impl System for Autoconnects {
    fn adapters(&mut self) -> Result<Vec<Adapter>, PlatformError> {
        self.0.adapters()
    }

    fn join(
        &mut self,
        record: &Recovery,
        password: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), PlatformError> {
        self.0.join(record, password, cancelled)
    }

    fn release(&mut self, record: &Recovery) -> Result<(), PlatformError> {
        self.0.release(record)?;
        *lock(&self.1.0.active) = vec![(OLD, ACTIVATING, OLD_UUID.into())];
        let daemon = self.1.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            lock(&daemon.0.active)[0].1 = ACTIVATED;
        });
        Ok(())
    }

    fn elsewhere(&mut self, record: &Recovery) -> Result<bool, PlatformError> {
        self.0.elsewhere(record)
    }

    fn rejoin(&mut self, record: &Recovery, previous: &[u8]) -> Result<(), PlatformError> {
        self.0.rejoin(record, previous)
    }
}

/// The activation can still fail, and then the record has to be there.
#[test]
fn leave_does_not_succeed_while_the_earlier_network_is_still_connecting() {
    let (daemon, dir) = (Daemon::new(true), folder());
    let system = NetworkManager {
        bus: daemon.clone(),
        held: None,
        moved: false,
    };
    let system = Autoconnects(system, daemon.clone());
    let mut switcher = Switcher::new(Some(dir.path().into()), system);
    switcher.join(SSID.into(), PASSWORD, &|| false).unwrap();
    switcher.leave().unwrap();
    assert_eq!(lock(&daemon.0.active)[0].1, ACTIVATED);
}
