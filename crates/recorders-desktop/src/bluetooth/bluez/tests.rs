use futures_lite::future::{block_on, or};
use recorders_core::{Bluetooth, Clock};
use zbus::{fdo, interface};

use super::*;
use crate::{
    bluetooth::{Air, DesktopBluetooth},
    dbus::pair,
};

const ADAPTER_PATH: &str = "/org/bluez/hci0";
const DEVICE_PATH: &str = "/org/bluez/hci0/dev_1";
const LOCAL: &str = "02:00:00:00:00:0A";
const PEER: &str = "02:00:00:00:00:0B";

type Properties = HashMap<String, OwnedVariant>;

/// A simulated bluetoothd.
#[derive(Clone, Default)]
struct Daemon(Arc<State>);

#[derive(Default)]
struct State {
    log: Mutex<Vec<String>>,
    off: Mutex<bool>,
    denied: Mutex<bool>,
    devices: Mutex<Vec<(&'static str, Properties)>>,
    servers: Mutex<Vec<Connection>>,
}

impl Daemon {
    fn note(&self, what: impl Into<String>) {
        lock(&self.0.log).push(what.into());
    }

    fn log(&self) -> Vec<String> {
        lock(&self.0.log).clone()
    }

    fn device(&self, path: &'static str, properties: Vec<(&str, Variant<'static>)>) {
        let mut all = vec![
            ("Address", Variant::new(PEER)),
            ("AddressType", Variant::new("random")),
            (
                "Adapter",
                Variant::new(zbus::ObjectPath::try_from(ADAPTER_PATH).unwrap()),
            ),
        ];
        all.extend(properties);
        let properties = all
            .into_iter()
            .map(|(name, value)| (name.into(), value.try_into().unwrap()))
            .collect();
        lock(&self.0.devices).push((path, properties));
    }

    fn bluetooth(&self) -> DesktopBluetooth<Bluez<Self, Self>> {
        DesktopBluetooth(Air::new(Bluez::new(self.clone(), self.clone())))
    }
}

struct Objects(Daemon);

#[interface(name = "org.freedesktop.DBus.ObjectManager")]
impl Objects {
    fn get_managed_objects(&self) -> ManagedObjects {
        let state = &self.0.0;
        let adapter: Properties = [
            ("Powered", Variant::new(!*lock(&state.off))),
            ("Address", Variant::new(LOCAL)),
        ]
        .into_iter()
        .map(|(name, value)| (name.into(), value.try_into().unwrap()))
        .collect();
        let mut objects = vec![(ADAPTER_PATH, ADAPTER, adapter)];
        for (path, properties) in lock(&state.devices).iter() {
            objects.push((path, DEVICE, properties.clone()));
        }
        objects
            .into_iter()
            .map(|(path, interface, properties)| {
                let interface = zbus::names::InterfaceName::try_from(interface).unwrap();
                (
                    zbus::ObjectPath::try_from(path).unwrap().into(),
                    HashMap::from([(interface.into(), properties)]),
                )
            })
            .collect()
    }
}

struct Adapter(Daemon);

#[interface(name = "org.bluez.Adapter1")]
impl Adapter {
    fn set_discovery_filter(&self, filter: HashMap<String, OwnedVariant>) {
        self.0.note(format!(
            "filter {:?} {:?}",
            property::<String>(&filter, "Transport"),
            property::<bool>(&filter, "DuplicateData"),
        ));
    }

    fn start_discovery(&self) -> fdo::Result<()> {
        if *lock(&self.0.0.denied) {
            return Err(fdo::Error::AccessDenied("synthetic".into()));
        }
        self.0.note("start");
        Ok(())
    }

    fn stop_discovery(&self) {
        self.0.note("stop");
        // BlueZ clears the signal strength of every device.
        for (_, properties) in lock(&self.0.0.devices).iter_mut() {
            properties.remove("RSSI");
        }
    }
}

struct Device(Daemon);

#[interface(name = "org.bluez.Device1")]
impl Device {
    fn disconnect(&self) {
        self.0.note("disconnect");
    }
}

#[async_trait]
impl Bus for Daemon {
    async fn connect(&self) -> zbus::Result<Connection> {
        let (client, server) = pair(|server| {
            server
                .serve_at("/", Objects(self.clone()))
                .serve_at(ADAPTER_PATH, Adapter(self.clone()))
                .serve_at(DEVICE_PATH, Device(self.clone()))
        })
        .await?;
        lock(&self.0.servers).push(server);
        Ok(client)
    }
}

/// A link that ends before the recorder answered.
struct Broken(Daemon);

#[async_trait]
impl AttChannel for Broken {
    async fn send(&self, _: &[u8]) -> Result<(), PlatformError> {
        Err(PlatformError::Disconnected)
    }

    async fn receive(&self) -> Result<Vec<u8>, PlatformError> {
        std::future::pending().await
    }
}

impl Drop for Broken {
    fn drop(&mut self) {
        self.0.note("closed");
    }
}

#[async_trait]
impl Connect for Daemon {
    async fn connect(
        &self,
        local: [u8; 6],
        peer: [u8; 6],
        random: bool,
    ) -> Result<Arc<dyn AttChannel>, PlatformError> {
        self.note(format!("connect {local:?} {peer:?} {random}"));
        Ok(Arc::new(Broken(self.clone())))
    }
}

/// Polls like the core: from a thread without an async runtime.
fn run<T>(future: impl Future<Output = T>) -> T {
    let clock = SystemClock::default();
    let limit = clock.sleep_until(Duration::from_secs(20));
    block_on(or(future, async {
        limit.await;
        panic!("the test hangs")
    }))
}

fn profile() -> GattProfile {
    let uuid = "06068d0c-6b97-11ef-b864-0240ac120002".to_owned();
    GattProfile {
        service: uuid.clone(),
        notify: uuid.clone(),
        write: uuid,
    }
}

const SHORT: Duration = Duration::from_millis(100);
const FILTER: &str = "filter Some(\"le\") Some(true)";

#[test]
fn a_scan_reports_only_devices_on_the_air_and_reads_them_before_it_stops() {
    let daemon = Daemon::default();
    let data = HashMap::from([
        (9_u16, Variant::new(vec![1_u8])),
        (2, Variant::new(vec![3_u8, 4])),
    ]);
    daemon.device(
        DEVICE_PATH,
        vec![
            ("Name", Variant::new("Synthetic")),
            ("RSSI", Variant::new(-50_i16)),
            ("ManufacturerData", Variant::new(data)),
        ],
    );
    let other = |address: &'static str| ("Address", Variant::new(address));
    // Remembered, and not heard by this scan.
    daemon.device("/org/bluez/hci0/dev_2", vec![other("02:00:00:00:00:0C")]);
    daemon.device(
        "/org/bluez/hci0/dev_3",
        vec![other("02:00:00:00:00:0D"), ("RSSI", Variant::new(0_i16))],
    );
    // Heard by another adapter.
    let elsewhere = zbus::ObjectPath::try_from("/org/bluez/hci1").unwrap();
    daemon.device(
        "/org/bluez/hci1/dev_4",
        vec![
            other("02:00:00:00:00:0E"),
            ("Adapter", Variant::new(elsewhere)),
            ("RSSI", Variant::new(-40_i16)),
        ],
    );
    let section = |company, data: &[u8]| ManufacturerData {
        company,
        data: data.into(),
    };
    let expected = Advertisement {
        peripheral: PEER.into(),
        name: Some("Synthetic".into()),
        manufacturer_data: vec![section(2, &[3, 4]), section(9, &[1])],
        rssi: Some(-50),
    };
    let found = run(daemon.bluetooth().scan(Vec::new(), SHORT));
    assert_eq!(found, Ok(vec![expected]));
    assert_eq!(daemon.log(), [FILTER, "start", "stop"]);
}

#[test]
fn a_link_names_the_address_type_and_bluez_releases_it_after_the_socket() {
    for (kind, random) in [("random", true), ("public", false)] {
        let daemon = Daemon::default();
        daemon.device(DEVICE_PATH, vec![("AddressType", Variant::new(kind))]);
        let peripheral = daemon.bluetooth().peripheral(PEER.into()).unwrap();
        let result = run(peripheral.connect(profile()));
        assert_eq!(result, Err(PlatformError::Disconnected));
        let connect = format!("connect [2, 0, 0, 0, 0, 10] [2, 0, 0, 0, 0, 11] {random}");
        assert_eq!(daemon.log(), [connect.as_str(), "closed", "disconnect"]);
    }
}

#[test]
fn a_refusal_and_an_adapter_that_is_off_are_different_errors() {
    let daemon = Daemon::default();
    *lock(&daemon.0.denied) = true;
    let refused = run(daemon.bluetooth().scan(Vec::new(), SHORT));
    assert!(
        matches!(refused, Err(PlatformError::PermissionDenied { .. })),
        "{refused:?}"
    );
    *lock(&daemon.0.off) = true;
    let off = run(daemon.bluetooth().scan(Vec::new(), SHORT));
    assert!(matches!(off, Err(PlatformError::Failed { .. })), "{off:?}");
}
