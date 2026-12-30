use std::{
    collections::{BTreeSet, VecDeque},
    time::Instant,
};

use btleplug::{
    Error, Result as BleResult,
    api::{BDAddr, Descriptor, PeripheralProperties, Service},
};
use futures_lite::{
    future::{block_on, or, poll_once},
    stream,
};
use recorders_core::{Bluetooth, Clock, SystemClock};
use tokio::sync::{Notify, broadcast};

use super::*;
use crate::bluetooth::{Air, DesktopBluetooth};

const SERVICE: Uuid = Uuid::from_u128(0x10);
const NOTIFY: Uuid = Uuid::from_u128(0x11);
const WRITE: Uuid = Uuid::from_u128(0x12);
const INFO: Uuid = Uuid::from_u128(0x13);
const DEVICE: Uuid = Uuid::from_u128(0xd1);

/// CoreBluetooth with one peripheral, as btleplug presents it.
#[derive(Clone, Debug)]
struct Fake(Arc<State>);

#[derive(Debug)]
struct State {
    log: Mutex<Vec<String>>,
    power: Mutex<CentralState>,
    prompt: Mutex<Option<Arc<Notify>>>,
    events: broadcast::Sender<CentralEvent>,
    values: broadcast::Sender<ValueNotification>,
    properties: Mutex<PeripheralProperties>,
    connected: Mutex<bool>,
    listed: Mutex<bool>,
    write_errors: Mutex<VecDeque<Error>>,
    /// Arrives after the report of the end.
    late: Mutex<Option<u8>>,
}

impl Fake {
    fn new() -> Self {
        Self(Arc::new(State {
            log: Mutex::default(),
            power: Mutex::new(CentralState::PoweredOn),
            prompt: Mutex::default(),
            events: broadcast::channel(64).0,
            values: broadcast::channel(64).0,
            properties: Mutex::new(PeripheralProperties {
                local_name: Some("GAP".into()),
                advertisement_name: Some("Synthetic".into()),
                rssi: Some(-50),
                manufacturer_data: [(9, vec![1]), (2, vec![3, 4])].into(),
                ..Default::default()
            }),
            connected: Mutex::new(false),
            listed: Mutex::new(false),
            write_errors: Mutex::default(),
            late: Mutex::default(),
        }))
    }

    fn bluetooth(&self) -> DesktopBluetooth<CentralRadio<Self>> {
        DesktopBluetooth(Air::new(CentralRadio::new(self.clone())))
    }

    fn note(&self, what: impl Into<String>) {
        lock(&self.0.log).push(what.into());
    }

    fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut lock(&self.0.log))
    }

    fn notify(&self, uuid: Uuid, value: u8) {
        let _ = self.0.values.send(ValueNotification {
            uuid,
            service_uuid: SERVICE,
            value: vec![value],
        });
    }

    fn report_end(&self) {
        let _ = self
            .0
            .events
            .send(CentralEvent::DeviceDisconnected(DEVICE.into()));
    }

    /// btleplug forgets a peripheral of macOS when its link ends.
    fn lose_link(&self) {
        *lock(&self.0.connected) = false;
        *lock(&self.0.listed) = false;
        self.report_end();
    }
}

fn stream_of<T: Clone + Send + 'static>(
    sender: &broadcast::Sender<T>,
) -> Pin<Box<dyn Stream<Item = T> + Send>> {
    let receiver = sender.subscribe();
    Box::pin(stream::unfold(receiver, |mut receiver| async {
        let item = receiver.recv().await.ok()?;
        Some((item, receiver))
    }))
}

#[async_trait]
impl Manager for Fake {
    type Adapter = Self;

    async fn adapters(&self) -> BleResult<Vec<Self>> {
        self.note("adapters");
        let prompt = lock(&self.0.prompt).clone();
        if let Some(prompt) = prompt {
            prompt.notified().await;
        }
        Ok(vec![self.clone()])
    }
}

#[async_trait]
impl Central for Fake {
    type Peripheral = Self;

    async fn events(&self) -> BleResult<Events> {
        Ok(stream_of(&self.0.events))
    }

    async fn start_scan(&self, _: ScanFilter) -> BleResult<()> {
        self.note("start");
        *lock(&self.0.listed) = true;
        let _ = self
            .0
            .events
            .send(CentralEvent::DeviceDiscovered(DEVICE.into()));
        Ok(())
    }

    async fn stop_scan(&self) -> BleResult<()> {
        self.note("stop");
        Ok(())
    }

    async fn peripherals(&self) -> BleResult<Vec<Self>> {
        Ok(lock(&self.0.listed)
            .then(|| self.clone())
            .into_iter()
            .collect())
    }

    async fn peripheral(&self, _: &PeripheralId) -> BleResult<Self> {
        Ok(self.clone())
    }

    async fn add_peripheral(&self, _: &PeripheralId) -> BleResult<Self> {
        unimplemented!()
    }

    async fn clear_peripherals(&self) -> BleResult<()> {
        unimplemented!()
    }

    async fn adapter_info(&self) -> BleResult<String> {
        unimplemented!()
    }

    async fn adapter_state(&self) -> BleResult<CentralState> {
        Ok(lock(&self.0.power).clone())
    }
}

#[async_trait]
impl btleplug::api::Peripheral for Fake {
    fn id(&self) -> PeripheralId {
        DEVICE.into()
    }

    fn address(&self) -> BDAddr {
        BDAddr::default()
    }

    fn mtu(&self) -> u16 {
        185
    }

    async fn properties(&self) -> BleResult<Option<PeripheralProperties>> {
        Ok(Some(lock(&self.0.properties).clone()))
    }

    fn services(&self) -> BTreeSet<Service> {
        // Another service has a characteristic with the same UUID.
        let service = |uuid, characteristics: &[(Uuid, CharPropFlags)]| Service {
            uuid,
            primary: true,
            characteristics: characteristics
                .iter()
                .map(|(id, properties)| Characteristic {
                    uuid: *id,
                    service_uuid: uuid,
                    properties: *properties,
                    descriptors: BTreeSet::new(),
                })
                .collect(),
        };
        [
            service(Uuid::from_u128(1), &[(NOTIFY, CharPropFlags::READ)]),
            service(
                SERVICE,
                &[
                    (NOTIFY, CharPropFlags::NOTIFY),
                    (WRITE, CharPropFlags::WRITE_WITHOUT_RESPONSE),
                    (INFO, CharPropFlags::READ),
                ],
            ),
        ]
        .into()
    }

    async fn is_connected(&self) -> BleResult<bool> {
        let connected = *lock(&self.0.connected);
        if !connected && let Some(value) = lock(&self.0.late).take() {
            self.notify(NOTIFY, value);
        }
        Ok(connected)
    }

    async fn connect(&self) -> BleResult<()> {
        self.note("connect");
        *lock(&self.0.connected) = true;
        Ok(())
    }

    async fn disconnect(&self) -> BleResult<()> {
        self.note("disconnect");
        self.lose_link();
        Ok(())
    }

    async fn discover_services(&self) -> BleResult<()> {
        Ok(())
    }

    async fn write(&self, to: &Characteristic, data: &[u8], kind: WriteType) -> BleResult<()> {
        assert_eq!((to.uuid, kind), (WRITE, WriteType::WithoutResponse));
        self.note(format!("write {data:?}"));
        lock(&self.0.write_errors).pop_front().map_or(Ok(()), Err)
    }

    async fn read(&self, from: &Characteristic) -> BleResult<Vec<u8>> {
        assert_eq!(from.uuid, INFO);
        Ok(b"info".to_vec())
    }

    async fn subscribe(&self, to: &Characteristic) -> BleResult<()> {
        assert_eq!((to.service_uuid, to.uuid), (SERVICE, NOTIFY));
        self.note("subscribe");
        // The first one can arrive before the subscription returns.
        self.notify(NOTIFY, 1);
        Ok(())
    }

    async fn unsubscribe(&self, _: &Characteristic) -> BleResult<()> {
        self.note("unsubscribe");
        Ok(())
    }

    async fn notifications(
        &self,
    ) -> BleResult<Pin<Box<dyn Stream<Item = ValueNotification> + Send>>> {
        Ok(stream_of(&self.0.values))
    }

    async fn write_descriptor(&self, _: &Descriptor, _: &[u8]) -> BleResult<()> {
        unimplemented!()
    }

    async fn read_descriptor(&self, _: &Descriptor) -> BleResult<Vec<u8>> {
        unimplemented!()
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
    GattProfile {
        service: SERVICE.to_string(),
        notify: NOTIFY.to_string(),
        write: WRITE.to_string(),
    }
}

const SHORT: Duration = Duration::from_millis(30);
const KIND: WriteKind = WriteKind::WithoutResponse;

#[test]
fn a_scan_reports_the_advertisement_and_skips_an_unknown_signal() {
    let fake = Fake::new();
    let bluetooth = fake.bluetooth();
    let section = |company, data: &[u8]| ManufacturerData {
        company,
        data: data.into(),
    };
    let expected = Advertisement {
        peripheral: DEVICE.to_string(),
        name: Some("Synthetic".into()),
        manufacturer_data: vec![section(2, &[3, 4]), section(9, &[1])],
        rssi: Some(-50),
    };
    assert_eq!(run(bluetooth.scan(Vec::new(), SHORT)), Ok(vec![expected]));
    lock(&fake.0.properties).rssi = Some(127);
    assert_eq!(run(bluetooth.scan(Vec::new(), SHORT)), Ok(Vec::new()));
    // Each new adapter object could show another prompt.
    assert_eq!(
        fake.take_log(),
        ["adapters", "start", "stop", "start", "stop"]
    );
}

#[test]
fn a_link_carries_the_profile_and_ends_with_a_disconnect() {
    let fake = Fake::new();
    let bluetooth = fake.bluetooth();
    let peripheral = bluetooth.peripheral(DEVICE.to_string()).unwrap();
    run(async {
        peripheral.connect(profile()).await.unwrap();
        assert_eq!(peripheral.receive().await, Ok(vec![1]));
        assert_eq!(peripheral.max_write(KIND).await, Ok(182));
        // btleplug would silently send this kind without a response.
        assert!(peripheral.max_write(WriteKind::WithResponse).await.is_err());
        peripheral.write(vec![7], KIND).await.unwrap();
        let info = peripheral.read(SERVICE.to_string(), INFO.to_string()).await;
        assert_eq!(info, Ok(b"info".to_vec()));
        fake.notify(INFO, 8);
        fake.notify(NOTIFY, 9);
        assert_eq!(peripheral.receive().await, Ok(vec![9]));
        fake.take_log();
        peripheral.disconnect().await.unwrap();
        assert_eq!(fake.take_log(), ["unsubscribe", "disconnect"]);
        assert_eq!(peripheral.receive().await, Err(PlatformError::Disconnected));
    });
}

#[test]
fn a_lost_link_delivers_its_last_notifications_and_the_next_one_scans_again() {
    let fake = Fake::new();
    let bluetooth = fake.bluetooth();
    let peripheral = bluetooth.peripheral(DEVICE.to_string()).unwrap();
    run(async {
        peripheral.connect(profile()).await.unwrap();
        // Windows can report the end of an earlier link after the new one opened.
        fake.report_end();
        fake.notify(NOTIFY, 2);
        assert_eq!(peripheral.receive().await, Ok(vec![1]));
        assert_eq!(peripheral.receive().await, Ok(vec![2]));
        // Longer than the last notifications of a link that ended may take.
        let clock = SystemClock::default();
        let ended = or(async { Some(peripheral.receive().await) }, async {
            clock.sleep_until(3 * LAST_NOTIFICATIONS).await;
            None
        });
        assert_eq!(ended.await, None);
        *lock(&fake.0.late) = Some(3);
        fake.lose_link();
        assert_eq!(peripheral.receive().await, Ok(vec![3]));
        assert_eq!(peripheral.receive().await, Err(PlatformError::Disconnected));
        // The old peripheral is still listed for a moment, but never connects.
        *lock(&fake.0.listed) = true;
        fake.take_log();
        peripheral.connect(profile()).await.unwrap();
    });
    let log = fake.take_log();
    let connect = log.iter().position(|entry| entry == "connect").unwrap();
    let scan = log.iter().position(|entry| entry == "start").unwrap();
    assert!(scan < connect, "{log:?}");
}

#[test]
fn an_error_after_the_end_of_the_link_means_disconnected() {
    let fake = Fake::new();
    let bluetooth = fake.bluetooth();
    let peripheral = bluetooth.peripheral(DEVICE.to_string()).unwrap();
    run(async {
        peripheral.connect(profile()).await.unwrap();
        let error = || Error::RuntimeError("synthetic".into());
        lock(&fake.0.write_errors).extend([error(), error()]);
        let refused = peripheral.write(vec![1], KIND).await;
        assert!(matches!(refused, Err(PlatformError::Failed { .. })));
        *lock(&fake.0.connected) = false;
        let lost = peripheral.write(vec![1], KIND).await;
        assert_eq!(lost, Err(PlatformError::Disconnected));
    });
}

#[test]
fn a_refused_prompt_is_a_permission_error_and_bluetooth_that_is_off_is_not() {
    let fake = Fake::new();
    *lock(&fake.0.power) = CentralState::Unknown;
    let bluetooth = fake.bluetooth();
    let refused = run(bluetooth.scan(Vec::new(), SHORT));
    assert!(matches!(
        refused,
        Err(PlatformError::PermissionDenied { .. })
    ));
    *lock(&fake.0.power) = CentralState::PoweredOff;
    let off = run(bluetooth.scan(Vec::new(), SHORT));
    assert!(matches!(off, Err(PlatformError::Failed { .. })));
    *lock(&fake.0.power) = CentralState::PoweredOn;
    run(bluetooth.scan(Vec::new(), SHORT)).unwrap();
}

#[test]
fn a_scan_that_gives_up_during_the_prompt_leaves_the_answer_to_the_next_one() {
    let fake = Fake::new();
    let prompt = Arc::new(Notify::new());
    *lock(&fake.0.prompt) = Some(prompt.clone());
    let bluetooth = fake.bluetooth();
    run(async {
        let mut scan = bluetooth.scan(Vec::new(), SHORT);
        assert_eq!(poll_once(&mut scan).await, None);
        let start = Instant::now();
        while lock(&fake.0.log).is_empty() {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::yield_now();
        }
        drop(scan);
        prompt.notify_one();
        assert_eq!(bluetooth.scan(Vec::new(), SHORT).await.unwrap().len(), 1);
    });
    // The first scan may start for a moment before it hears that nobody waits.
    let log = fake.take_log();
    assert_eq!(log.iter().filter(|entry| *entry == "adapters").count(), 1);
}
