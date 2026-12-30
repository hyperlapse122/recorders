use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use futures_lite::future::{block_on, or, poll_once};
use recorders_core::{
    Clock, GattProfile, ManualClock, Peripheral, PlatformError, SystemClock, WriteKind, async_trait,
};
use tokio::sync::{Mutex as AsyncMutex, mpsc};

use super::*;
use crate::testing::{AttDialer, att_peripheral};

const SERVICE: &str = "06068d0c-6b97-11ef-b864-0240ac120002";
const COMMAND: &str = "06068d1c-6b97-11ef-b864-0241ac120002";
const NOTIFY: &str = "06068d2c-6b97-11ef-b864-0242ac120002";
const INFO: &str = "06068d3c-6b97-11ef-b864-0243ac120002";
const CCCD: &str = "00002902-0000-1000-8000-00805f9b34fb";

/// Carries PDUs to the client. `None` after the recorder ended the link.
type Outbox = Arc<Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>>;
type Exchange = (Vec<u8>, Vec<Vec<u8>>);

/// The recorder's end of one connection: it expects these PDUs and answers
/// each with some others.
struct Script {
    expected: Mutex<VecDeque<Exchange>>,
    inbox: AsyncMutex<mpsc::UnboundedReceiver<Vec<u8>>>,
    outbox: Outbox,
    open: Arc<AtomicUsize>,
    /// The PDUs that the recorder still expects.
    left: Arc<AtomicUsize>,
}

impl Drop for Script {
    fn drop(&mut self) {
        self.open.fetch_sub(1, SeqCst);
    }
}

#[async_trait]
impl AttChannel for Script {
    async fn send(&self, pdu: &[u8]) -> Result<(), PlatformError> {
        let next = lock(&self.expected).pop_front();
        let Some((expected, replies)) = next else {
            panic!("unexpected {pdu:02x?}");
        };
        assert_eq!(pdu, expected);
        for reply in replies {
            if let Some(outbox) = &*lock(&self.outbox) {
                let _ = outbox.send(reply);
            }
        }
        self.left.fetch_sub(1, SeqCst);
        Ok(())
    }

    async fn receive(&self) -> Result<Vec<u8>, PlatformError> {
        let mut inbox = self.inbox.lock().await;
        inbox.recv().await.ok_or(PlatformError::Disconnected)
    }
}

/// Hands out one script for each connection.
#[derive(Default)]
struct Recorder {
    scripts: Mutex<VecDeque<Vec<Exchange>>>,
    outbox: Mutex<Option<Outbox>>,
    open: Arc<AtomicUsize>,
    left: Arc<AtomicUsize>,
}

impl Recorder {
    fn new(scripts: impl IntoIterator<Item = Vec<Exchange>>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(scripts.into_iter().collect()),
            ..Self::default()
        })
    }

    fn peripheral(self: &Arc<Self>) -> Arc<dyn Peripheral> {
        att_peripheral(self.clone(), Arc::new(SystemClock::default()))
    }

    fn send(&self, pdu: Vec<u8>) {
        let outbox = lock(&self.outbox).clone().unwrap();
        lock(&outbox).as_ref().unwrap().send(pdu).unwrap();
    }

    fn hang_up(&self) {
        let outbox = lock(&self.outbox).clone().unwrap();
        lock(&outbox).take();
    }

    fn open(&self) -> usize {
        self.open.load(SeqCst)
    }
}

#[async_trait]
impl AttDialer for Recorder {
    async fn dial(&self) -> Result<Arc<dyn AttChannel>, PlatformError> {
        assert_eq!(self.open.fetch_add(1, SeqCst), 0, "two links at once");
        let script = lock(&self.scripts).pop_front().unwrap();
        self.left.store(script.len(), SeqCst);
        let (sender, inbox) = mpsc::unbounded_channel();
        let outbox = Arc::new(Mutex::new(Some(sender)));
        *lock(&self.outbox) = Some(outbox.clone());
        Ok(Arc::new(Script {
            expected: Mutex::new(script.into()),
            inbox: AsyncMutex::new(inbox),
            outbox,
            open: self.open.clone(),
            left: self.left.clone(),
        }))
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

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let limit = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < limit, "no {what}");
        std::thread::yield_now();
    }
}

fn profile() -> GattProfile {
    GattProfile {
        service: SERVICE.into(),
        notify: NOTIFY.into(),
        write: COMMAND.into(),
    }
}

fn long(uuid: &str) -> [u8; 16] {
    parse(uuid).unwrap().as_u128().to_le_bytes()
}

fn characteristic(handle: u16, properties: u8, value: u16, uuid: &str) -> Vec<u8> {
    let mut pdu = vec![0x09, 21];
    pdu.extend(handle.to_le_bytes());
    pdu.push(properties);
    pdu.extend(value.to_le_bytes());
    pdu.extend(long(uuid));
    pdu
}

fn service() -> Exchange {
    let mut entry = vec![0x11, 20, 4, 0, 11, 0];
    entry.extend(long(SERVICE));
    (packet(0x10, &[4, u16::MAX, 0x2800]), vec![entry])
}

/// The services after `service`, for a read that asks for all of them again.
fn no_more_services() -> Exchange {
    (
        packet(0x10, &[12, u16::MAX, 0x2800]),
        vec![vec![1, 0x10, 0, 0, 10]],
    )
}

fn services() -> Vec<Exchange> {
    vec![
        (
            packet(0x10, &[1, u16::MAX, 0x2800]),
            vec![vec![0x11, 6, 1, 0, 3, 0, 0x00, 0x18]],
        ),
        service(),
        no_more_services(),
    ]
}

fn characteristics() -> Vec<Exchange> {
    vec![
        (
            packet(8, &[4, 11, 0x2803]),
            vec![characteristic(5, 4, 6, COMMAND)],
        ),
        (
            packet(8, &[6, 11, 0x2803]),
            vec![characteristic(7, 0x10, 8, NOTIFY)],
        ),
        (
            packet(8, &[8, 11, 0x2803]),
            vec![characteristic(10, 2, 11, INFO)],
        ),
        (packet(8, &[11, 11, 0x2803]), vec![vec![1, 8, 0, 0, 10]]),
    ]
}

/// A recorder with 128-bit UUIDs whose own MTU is 247.
fn opening(descriptor: Vec<u8>) -> Vec<Exchange> {
    let mut script = vec![
        // The recorder asks for its MTU in between, and a reply to the
        // Bluetooth daemon arrives on the same link.
        (
            vec![2, 5, 2],
            vec![vec![2, 247, 0], vec![9, 4, 1, 0, 1, 0], vec![3, 5, 2]],
        ),
        (vec![3, 5, 2], vec![]),
    ];
    script.extend(services());
    script.extend(characteristics());
    script.push((packet(4, &[9, 9]), vec![descriptor]));
    // The first notification overtakes the end of the subscription.
    script.push((
        packet(0x12, &[9, 1]),
        vec![vec![0x1b, 8, 0, 41], vec![0x13]],
    ));
    script
}

fn short_descriptor() -> Vec<u8> {
    vec![5, 1, 9, 0, 2, 0x29]
}

fn failure<T: std::fmt::Debug>(result: Result<T, PlatformError>) -> String {
    match result {
        Err(PlatformError::Failed { reason }) => reason,
        other => panic!("{other:?}"),
    }
}

#[test]
fn negotiates_both_mtus_discovers_attributes_and_reads_notifications() {
    let mut long_descriptor = vec![5, 2, 9, 0];
    long_descriptor.extend(long(CCCD));
    for descriptor in [short_descriptor(), long_descriptor] {
        let mut script = opening(descriptor);
        // The first notification belongs to another characteristic.
        script.push((
            vec![0x52, 6, 0, 7, 8],
            vec![vec![0x1b, 14, 0, 72], vec![0x1b, 8, 0, 4, 2]],
        ));
        script.extend(services());
        script.extend(characteristics());
        script.push((
            packet(0x0a, &[11]),
            vec![vec![1, 0x10, 0, 0, 10], b"\x0binfo".to_vec()],
        ));
        let recorder = Recorder::new([script]);
        let peripheral = recorder.peripheral();
        run(async {
            peripheral.connect(profile()).await.unwrap();
            let kind = WriteKind::WithoutResponse;
            assert_eq!(peripheral.max_write(kind).await, Ok(244));
            assert_eq!(peripheral.receive().await, Ok(vec![41]));
            peripheral.write(vec![7, 8], kind).await.unwrap();
            assert_eq!(peripheral.receive().await, Ok(vec![4, 2]));
            let info = peripheral.read(SERVICE.into(), INFO.into()).await;
            assert_eq!(info, Ok(b"info".to_vec()));
        });
    }
}

/// A recorder with 16-bit UUIDs that refuses a larger MTU.
fn short_opening() -> Vec<Exchange> {
    vec![
        (vec![2, 5, 2], vec![vec![1, 2, 0, 0, 6]]),
        (
            packet(0x10, &[1, u16::MAX, 0x2800]),
            vec![vec![0x11, 6, 1, 0, 0xff, 0xff, 0x10, 0x19]],
        ),
        (
            packet(8, &[1, u16::MAX, 0x2803]),
            vec![vec![
                9, 7, 2, 0, 0x10, 3, 0, 0xb0, 0x2b, 5, 0, 0x0a, 6, 0, 0xb1, 0x2b,
            ]],
        ),
        (
            packet(8, &[6, u16::MAX, 0x2803]),
            vec![vec![1, 8, 6, 0, 0x0a]],
        ),
        (packet(4, &[4, 4]), vec![vec![5, 1, 4, 0, 2, 0x29]]),
        (packet(0x12, &[4, 1]), vec![vec![0x13]]),
    ]
}

fn short_profile() -> GattProfile {
    let full = |id| format!("0000{id}-0000-1000-8000-00805f9b34fb");
    GattProfile {
        service: full("1910"),
        notify: full("2bb0"),
        write: full("2bb1"),
    }
}

#[test]
fn acknowledged_writes_wait_for_the_recorder_and_report_a_refusal() {
    let mut script = short_opening();
    script.push((vec![0x12, 6, 0, 1], vec![vec![0x13]]));
    script.push((vec![0x12, 6, 0, 2], vec![vec![1, 0x12, 6, 0, 0x80]]));
    let recorder = Recorder::new([script]);
    let peripheral = recorder.peripheral();
    run(async {
        peripheral.connect(short_profile()).await.unwrap();
        let kind = WriteKind::WithResponse;
        assert_eq!(peripheral.max_write(kind).await, Ok(20));
        assert_eq!(peripheral.write(vec![1], kind).await, Ok(()));
        assert!(failure(peripheral.write(vec![2], kind).await).contains("0x80"));
        // The script would panic on a PDU for one of these.
        failure(peripheral.write(vec![0; 21], kind).await);
        failure(peripheral.write(vec![3], WriteKind::WithoutResponse).await);
        failure(peripheral.max_write(WriteKind::WithoutResponse).await);
    });
}

#[test]
fn reads_a_value_that_is_longer_than_one_packet() {
    let mut script = short_opening();
    let again: Vec<_> = script[1..4].to_vec();
    let chunk = |opcode, value: u8| {
        let mut pdu = vec![opcode];
        pdu.extend([value; 22]);
        vec![pdu]
    };
    script.extend(again.clone());
    script.push((packet(0x0a, &[6]), chunk(0x0b, 1)));
    script.push((packet(0x0c, &[6, 22]), chunk(0x0d, 2)));
    script.push((packet(0x0c, &[6, 44]), vec![vec![0x0d, 3]]));
    // This one ends exactly with the first packet.
    script.extend(again);
    script.push((packet(0x0a, &[6]), chunk(0x0b, 4)));
    script.push((packet(0x0c, &[6, 22]), vec![vec![1, 0x0c, 6, 0, 0x0b]]));
    let recorder = Recorder::new([script]);
    let peripheral = recorder.peripheral();
    let GattProfile { service, write, .. } = short_profile();
    run(async {
        peripheral.connect(short_profile()).await.unwrap();
        let value = peripheral.read(service.clone(), write.clone()).await;
        assert_eq!(value, Ok([[1; 22].as_slice(), &[2; 22], &[3]].concat()));
        let value = peripheral.read(service, write).await;
        assert_eq!(value, Ok(vec![4; 22]));
    });
}

#[test]
fn a_failed_connect_closes_the_channel_and_says_what_is_missing() {
    let none = vec![vec![1, 0x10, 0, 0, 10]];
    // Handles that do not advance would keep the discovery running for ever.
    let stuck = vec![vec![0x11, 6, 0, 0, 0, 0, 0x00, 0x18]];
    for (services, expected) in [(none, SERVICE), (stuck, "malformed")] {
        let recorder = Recorder::new([vec![
            (vec![2, 5, 2], vec![vec![3, 23, 0]]),
            (packet(0x10, &[1, u16::MAX, 0x2800]), services),
        ]]);
        let peripheral = recorder.peripheral();
        let reason = failure(run(peripheral.connect(profile())));
        assert!(reason.contains(expected), "{reason}");
        assert_eq!(recorder.open(), 0);
    }
}

#[test]
fn a_missing_response_ends_the_link_after_five_seconds() {
    let mut script = short_opening();
    script.push((vec![0x12, 6, 0, 1], vec![]));
    let recorder = Recorder::new([script]);
    let clock = ManualClock::default();
    let peripheral = att_peripheral(recorder.clone(), Arc::new(clock.clone()));
    run(async {
        peripheral.connect(short_profile()).await.unwrap();
        assert_eq!(clock.now(), Duration::ZERO);
        let written = peripheral.write(vec![1], WriteKind::WithResponse).await;
        assert!(failure(written).contains("did not answer"));
        assert_eq!(clock.now(), Duration::from_secs(5));
        assert_eq!(peripheral.receive().await, Err(PlatformError::Disconnected));
    });
    wait_for("closed channel", || recorder.open() == 0);
}

#[test]
fn notifications_before_the_end_of_the_link_are_delivered() {
    let recorder = Recorder::new([opening(short_descriptor())]);
    let peripheral = recorder.peripheral();
    run(async {
        peripheral.connect(profile()).await.unwrap();
        assert_eq!(peripheral.receive().await, Ok(vec![41]));
        // A lost future loses no notification.
        assert_eq!(poll_once(peripheral.receive()).await, None);
        recorder.send(vec![0x1b, 8, 0, 1]);
        recorder.send(vec![0x1b, 8, 0]);
        recorder.send(vec![0x1b, 8, 0, 2]);
        recorder.hang_up();
        assert_eq!(peripheral.receive().await, Ok(vec![1]));
        assert_eq!(peripheral.receive().await, Ok(vec![]));
        assert_eq!(peripheral.receive().await, Ok(vec![2]));
        let ended = Err(PlatformError::Disconnected);
        assert_eq!(peripheral.receive().await, ended);
        assert_eq!(peripheral.receive().await, ended);
        let written = peripheral.write(vec![1], WriteKind::WithoutResponse).await;
        assert_eq!(written, Err(PlatformError::Disconnected));
    });
}

#[test]
fn disconnect_ends_a_pending_receive_and_closes_the_channel() {
    let recorder = Recorder::new([
        opening(short_descriptor()),
        opening(short_descriptor()),
        opening(short_descriptor()),
    ]);
    let peripheral = recorder.peripheral();
    run(async {
        assert_eq!(peripheral.disconnect().await, Ok(()));
        for _ in 0..2 {
            peripheral.connect(profile()).await.unwrap();
            assert_eq!(peripheral.receive().await, Ok(vec![41]));
            let mut pending = peripheral.receive();
            assert_eq!(poll_once(&mut pending).await, None);
            assert_eq!(peripheral.disconnect().await, Ok(()));
            assert_eq!(recorder.open(), 0);
            assert_eq!(pending.await, Err(PlatformError::Disconnected));
            assert_eq!(peripheral.disconnect().await, Ok(()));
        }
        peripheral.connect(profile()).await.unwrap();
    });
    drop(peripheral);
    wait_for("closed channel", || recorder.open() == 0);
}

#[test]
fn a_connect_that_is_dropped_at_any_point_leaves_no_link() {
    let answer_to_the_recorder = [3, 5, 2];
    for silent in 0..opening(short_descriptor()).len() {
        let mut stuck = opening(short_descriptor());
        stuck.truncate(silent + 1);
        if stuck[silent].0 == answer_to_the_recorder {
            continue;
        }
        stuck[silent].1.clear();
        let recorder = Recorder::new([stuck, opening(short_descriptor())]);
        recorder.left.store(usize::MAX, SeqCst);
        let peripheral = recorder.peripheral();
        run(async {
            let mut connect = peripheral.connect(profile());
            assert_eq!(poll_once(&mut connect).await, None);
            wait_for("silent recorder", || recorder.left.load(SeqCst) == 0);
            assert_eq!(poll_once(&mut connect).await, None);
            drop(connect);
            // The next attempt waits for the end of the first. `dial` fails the
            // test when two links are open.
            peripheral.connect(profile()).await.unwrap();
            assert_eq!(peripheral.receive().await, Ok(vec![41]));
            assert_eq!(peripheral.disconnect().await, Ok(()));
        });
        assert_eq!(recorder.open(), 0, "after step {silent}");
    }
}

#[test]
fn a_dropped_write_still_reaches_the_recorder() {
    let mut script = opening(short_descriptor());
    script.push((vec![0x52, 6, 0, 1], vec![vec![0x1b, 8, 0, 9]]));
    let recorder = Recorder::new([script]);
    let peripheral = recorder.peripheral();
    run(async {
        peripheral.connect(profile()).await.unwrap();
        assert_eq!(peripheral.receive().await, Ok(vec![41]));
        let _ = poll_once(peripheral.write(vec![1], WriteKind::WithoutResponse)).await;
        assert_eq!(peripheral.receive().await, Ok(vec![9]));
    });
}
