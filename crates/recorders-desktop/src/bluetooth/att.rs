//! A GATT client over an ATT channel: the LE fixed channel of Linux, or the
//! simulated radio of a test tool.
//!
//! One task owns the channel. The Bluetooth daemon of Linux shares the link and
//! causes traffic of its own on it, so only a matching reply counts.

use std::{
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU16, Ordering::Relaxed},
    },
    time::Duration,
};

use recorders_core::{Clock, GattProfile, PlatformError, WriteKind, async_trait};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use super::peripheral::{Alive, Link};
use crate::{
    failed, lock,
    runtime::{self, Stop, Stopped},
};

const MTU: u16 = 517;
const LEAST_MTU: u16 = 23;
/// The longest value of an attribute.
const LONGEST: usize = 512;
const RESPONSE_LIMIT: Duration = Duration::from_secs(5);
const SEND_LIMIT: Duration = Duration::from_secs(8);

const FIND_INFORMATION: u8 = 0x04;
const READ_BY_TYPE: u8 = 0x08;
const READ: u8 = 0x0a;
const READ_BLOB: u8 = 0x0c;
const READ_BY_GROUP: u8 = 0x10;
const WRITE: u8 = 0x12;
const WRITE_COMMAND: u8 = 0x52;

const PRIMARY_SERVICE: u16 = 0x2800;
const CHARACTERISTIC: u16 = 0x2803;
const CLIENT_CONFIGURATION: u16 = 0x2902;

const PROPERTY_READ: u8 = 0x02;
const PROPERTY_WRITE_COMMAND: u8 = 0x04;
const PROPERTY_WRITE: u8 = 0x08;
const PROPERTY_NOTIFY: u8 = 0x10;

/// A connected ATT bearer. Dropping it closes the connection.
#[cfg_attr(
    not(feature = "_testing"),
    allow(unreachable_pub, reason = "the `testing` module exports it")
)]
#[async_trait]
pub trait AttChannel: Send + Sync + 'static {
    /// Sends one PDU.
    async fn send(&self, pdu: &[u8]) -> Result<(), PlatformError>;

    /// Waits for the next PDU. Losing the future must lose no PDU.
    async fn receive(&self) -> Result<Vec<u8>, PlatformError>;
}

enum Reply {
    Response(Vec<u8>),
    Refused(u8),
}

type Answer = oneshot::Sender<Result<Reply, PlatformError>>;

enum Outgoing {
    Command(Vec<u8>, oneshot::Sender<()>),
    Request(Vec<u8>, Answer),
}

struct Pending {
    opcode: u8,
    answer: Answer,
    deadline: Pin<Box<dyn Future<Output = ()> + Send>>,
}

struct Shared {
    mtu: AtomicU16,
    peer_mtu: AtomicU16,
    /// The handle whose notifications count, or 0.
    notify: AtomicU16,
}

/// The task that owns the channel.
struct Bearer {
    channel: Arc<dyn AttChannel>,
    clock: Arc<dyn Clock>,
    shared: Arc<Shared>,
    outgoing: mpsc::UnboundedReceiver<Outgoing>,
    notifications: mpsc::UnboundedSender<Vec<u8>>,
    pending: Option<Pending>,
}

impl Bearer {
    async fn run(mut self, stopped: Stopped, alive: Alive) {
        tokio::select! {
            biased;
            _ = stopped => (),
            _ = self.carry() => (),
        }
        // The channel closes before anyone learns that the link has ended.
        drop(self);
        drop(alive);
    }

    async fn carry(&mut self) -> Result<(), PlatformError> {
        loop {
            let idle = self.pending.is_none();
            let deadline = async {
                match &mut self.pending {
                    Some(pending) => pending.deadline.as_mut().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                pdu = self.channel.receive() => self.route(pdu?).await?,
                () = deadline => {
                    // ATT allows no other request after one without a response.
                    if let Some(pending) = self.pending.take() {
                        let _ = pending.answer.send(Err(failed("the recorder did not answer")));
                    }
                    return Ok(());
                }
                Some(outgoing) = self.outgoing.recv(), if idle => {
                    self.transmit(outgoing).await?;
                }
            }
        }
    }

    async fn route(&mut self, pdu: Vec<u8>) -> Result<(), PlatformError> {
        if let Some(pending) = &self.pending {
            let reply = match pdu.as_slice() {
                [0x01, opcode, _, _, code] if *opcode == pending.opcode => {
                    Some(Reply::Refused(*code))
                }
                [opcode, ..] if *opcode == pending.opcode + 1 => Some(Reply::Response(pdu.clone())),
                _ => None,
            };
            if let Some(reply) = reply {
                if let Some(pending) = self.pending.take() {
                    let _ = pending.answer.send(Ok(reply));
                }
                return Ok(());
            }
        }
        match pdu.as_slice() {
            [0x02, low, high] => {
                let mtu = u16::from_le_bytes([*low, *high]);
                self.shared
                    .peer_mtu
                    .store(mtu.clamp(LEAST_MTU, MTU), Relaxed);
                self.send(&packet(0x03, &[MTU])).await?;
            }
            [0x1b, low, high, value @ ..] => {
                let handle = u16::from_le_bytes([*low, *high]);
                if handle != 0 && handle == self.shared.notify.load(Relaxed) {
                    let _ = self.notifications.send(value.to_vec());
                }
            }
            _ => (),
        }
        Ok(())
    }

    async fn transmit(&mut self, outgoing: Outgoing) -> Result<(), PlatformError> {
        match outgoing {
            Outgoing::Command(pdu, sent) => {
                self.send(&pdu).await?;
                let _ = sent.send(());
            }
            Outgoing::Request(pdu, answer) => {
                self.send(&pdu).await?;
                self.pending = Some(Pending {
                    opcode: pdu[0],
                    answer,
                    deadline: self.clock.sleep_until(self.clock.now() + RESPONSE_LIMIT),
                });
            }
        }
        Ok(())
    }

    async fn send(&mut self, pdu: &[u8]) -> Result<(), PlatformError> {
        let deadline = self.clock.sleep_until(self.clock.now() + SEND_LIMIT);
        tokio::select! {
            biased;
            sent = self.channel.send(pdu) => sent,
            () = deadline => Err(PlatformError::Disconnected),
        }
    }
}

struct Characteristic {
    declaration: u16,
    properties: u8,
    value: u16,
    uuid: Uuid,
}

/// A link that is subscribed to a profile's notifications.
pub(crate) struct AttLink {
    shared: Arc<Shared>,
    outgoing: mpsc::UnboundedSender<Outgoing>,
    notifications: tokio::sync::Mutex<mpsc::UnboundedReceiver<Vec<u8>>>,
    /// Dropping the link stops its task, also while it is being opened.
    stop: Mutex<Option<Stop>>,
    write: u16,
    write_properties: u8,
}

impl AttLink {
    pub(crate) async fn open(
        channel: Arc<dyn AttChannel>,
        profile: &GattProfile,
        clock: Arc<dyn Clock>,
        alive: Alive,
    ) -> Result<Arc<dyn Link>, PlatformError> {
        let shared = Arc::new(Shared {
            mtu: AtomicU16::new(LEAST_MTU),
            peer_mtu: AtomicU16::new(MTU),
            notify: AtomicU16::new(0),
        });
        let (outgoing, receiver) = mpsc::unbounded_channel();
        let (sender, notifications) = mpsc::unbounded_channel();
        let (stop, stopped) = runtime::stop();
        let bearer = Bearer {
            channel,
            clock,
            shared: shared.clone(),
            outgoing: receiver,
            notifications: sender,
            pending: None,
        };
        runtime::handle().spawn(bearer.run(stopped, alive));
        let mut link = Self {
            shared,
            outgoing,
            notifications: tokio::sync::Mutex::new(notifications),
            stop: Mutex::new(Some(stop)),
            write: 0,
            write_properties: 0,
        };
        link.subscribe(profile).await?;
        Ok(Arc::new(link))
    }

    async fn subscribe(&mut self, profile: &GattProfile) -> Result<(), PlatformError> {
        if let Some(response) = self.request_unless_missing(packet(0x02, &[MTU])).await? {
            let mtu = word(&response, 1).ok_or_else(malformed)?;
            self.shared.mtu.store(mtu.clamp(LEAST_MTU, MTU), Relaxed);
        }
        let (first, last) = self.service(&profile.service).await?;
        let characteristics = self.characteristics(first, last).await?;

        let write = find(&characteristics, &profile.write)?;
        if write.properties & (PROPERTY_WRITE | PROPERTY_WRITE_COMMAND) == 0 {
            return Err(unsupported(&profile.write, "writes"));
        }
        (self.write, self.write_properties) = (write.value, write.properties);

        let notify = find(&characteristics, &profile.notify)?;
        if notify.properties & PROPERTY_NOTIFY == 0 {
            return Err(unsupported(&profile.notify, "notifications"));
        }
        let end = characteristics
            .iter()
            .map(|other| other.declaration)
            .filter(|declaration| *declaration > notify.declaration)
            .min()
            .map_or(last, |next| next - 1);
        let descriptors = self
            .discover(notify.value.saturating_add(1), end, FIND_INFORMATION, None)
            .await?;
        let configuration = descriptors
            .iter()
            .find(|entry| uuid(&entry[2..]) == Some(short(CLIENT_CONFIGURATION)))
            .and_then(|entry| word(entry, 0))
            .ok_or_else(|| unsupported(&profile.notify, "notifications"))?;
        // The first notification can arrive before the response.
        self.shared.notify.store(notify.value, Relaxed);
        self.request(packet(WRITE, &[configuration, 1])).await?;
        Ok(())
    }

    async fn service(&self, wanted: &str) -> Result<(u16, u16), PlatformError> {
        let id = parse(wanted)?;
        self.discover(1, u16::MAX, READ_BY_GROUP, Some(PRIMARY_SERVICE))
            .await?
            .iter()
            .find(|entry| uuid(&entry[4..]) == Some(id))
            .and_then(|entry| Some((word(entry, 0)?, word(entry, 2)?)))
            .ok_or_else(|| failed(format!("the recorder has no service {wanted}")))
    }

    async fn characteristics(
        &self,
        first: u16,
        last: u16,
    ) -> Result<Vec<Characteristic>, PlatformError> {
        self.discover(first, last, READ_BY_TYPE, Some(CHARACTERISTIC))
            .await?
            .iter()
            .map(|entry| {
                Some(Characteristic {
                    declaration: word(entry, 0)?,
                    properties: entry[2],
                    value: word(entry, 3)?,
                    uuid: uuid(&entry[5..])?,
                })
            })
            .collect::<Option<_>>()
            .ok_or_else(malformed)
    }

    /// Collects the entries between two handles, over as many requests as needed.
    async fn discover(
        &self,
        mut first: u16,
        last: u16,
        opcode: u8,
        group: Option<u16>,
    ) -> Result<Vec<Vec<u8>>, PlatformError> {
        let mut entries = Vec::new();
        while first <= last {
            let mut pdu = packet(opcode, &[first, last]);
            pdu.extend(group.iter().flat_map(|group| group.to_le_bytes()));
            let Some(reply) = self.request_unless_missing(pdu).await? else {
                break;
            };
            let length = match (opcode, reply.get(1)) {
                (FIND_INFORMATION, Some(1)) => 4,
                (FIND_INFORMATION, Some(2)) => 18,
                (READ_BY_TYPE, Some(7 | 21)) | (READ_BY_GROUP, Some(6 | 20)) => {
                    usize::from(reply[1])
                }
                _ => return Err(malformed()),
            };
            let payload = &reply[2..];
            if payload.is_empty() || !payload.len().is_multiple_of(length) {
                return Err(malformed());
            }
            for entry in payload.chunks_exact(length) {
                let handle = word(entry, 0).ok_or_else(malformed)?;
                let end = if opcode == READ_BY_GROUP {
                    word(entry, 2).ok_or_else(malformed)?
                } else {
                    handle
                };
                // Anything else could keep this loop running for ever.
                if handle < first || end < handle || end > last {
                    return Err(malformed());
                }
                entries.push(entry.to_vec());
                if end == last {
                    return Ok(entries);
                }
                first = end + 1;
            }
        }
        Ok(entries)
    }

    /// Sends a request. Returns `None` when the recorder does not support it, or
    /// has no such attribute.
    async fn request_unless_missing(&self, pdu: Vec<u8>) -> Result<Option<Vec<u8>>, PlatformError> {
        match self.exchange(pdu).await? {
            Reply::Response(response) => Ok(Some(response)),
            Reply::Refused(0x06 | 0x0a) => Ok(None),
            Reply::Refused(code) => Err(refused(code)),
        }
    }

    async fn request(&self, pdu: Vec<u8>) -> Result<Vec<u8>, PlatformError> {
        match self.exchange(pdu).await? {
            Reply::Response(response) => Ok(response),
            Reply::Refused(code) => Err(refused(code)),
        }
    }

    async fn exchange(&self, pdu: Vec<u8>) -> Result<Reply, PlatformError> {
        let (answer, reply) = oneshot::channel();
        self.outgoing
            .send(Outgoing::Request(pdu, answer))
            .map_err(|_| PlatformError::Disconnected)?;
        reply.await.unwrap_or(Err(PlatformError::Disconnected))
    }

    fn mtu(&self) -> usize {
        let mtu = self.shared.mtu.load(Relaxed);
        usize::from(mtu.min(self.shared.peer_mtu.load(Relaxed)))
    }
}

#[async_trait]
impl Link for AttLink {
    fn max_write(&self, kind: WriteKind) -> Result<usize, PlatformError> {
        let needed = match kind {
            WriteKind::WithResponse => PROPERTY_WRITE,
            WriteKind::WithoutResponse => PROPERTY_WRITE_COMMAND,
        };
        if self.write_properties & needed == 0 {
            return Err(failed("the recorder does not support this kind of write"));
        }
        Ok((self.mtu() - 3).min(LONGEST))
    }

    async fn write(&self, data: Vec<u8>, kind: WriteKind) -> Result<(), PlatformError> {
        let opcode = match kind {
            WriteKind::WithResponse => WRITE,
            WriteKind::WithoutResponse => WRITE_COMMAND,
        };
        let mut pdu = packet(opcode, &[self.write]);
        pdu.extend(data);
        if kind == WriteKind::WithResponse {
            return self.request(pdu).await.map(drop);
        }
        let (sender, sent) = oneshot::channel();
        self.outgoing
            .send(Outgoing::Command(pdu, sender))
            .map_err(|_| PlatformError::Disconnected)?;
        sent.await.map_err(|_| PlatformError::Disconnected)
    }

    async fn read(&self, service: &str, characteristic: &str) -> Result<Vec<u8>, PlatformError> {
        let (first, last) = self.service(service).await?;
        let characteristics = self.characteristics(first, last).await?;
        let found = find(&characteristics, characteristic)?;
        if found.properties & PROPERTY_READ == 0 {
            return Err(unsupported(characteristic, "reads"));
        }
        let mut value = self
            .request(packet(READ, &[found.value]))
            .await?
            .split_off(1);
        let mut full = value.len() == self.mtu() - 1;
        while full && value.len() < LONGEST {
            let blob = packet(READ_BLOB, &[found.value, value.len() as u16]);
            let chunk = match self.exchange(blob).await? {
                Reply::Response(response) => response,
                // The value ended with the last packet, and cannot be longer.
                Reply::Refused(0x07 | 0x0b) => break,
                Reply::Refused(code) => return Err(refused(code)),
            };
            full = chunk.len() == self.mtu();
            value.extend(&chunk[1..]);
        }
        Ok(value)
    }

    async fn receive(&self) -> Result<Vec<u8>, PlatformError> {
        let mut notifications = self.notifications.lock().await;
        notifications
            .recv()
            .await
            .ok_or(PlatformError::Disconnected)
    }

    fn stop(&self) {
        lock(&self.stop).take();
    }
}

fn find<'a>(
    characteristics: &'a [Characteristic],
    wanted: &str,
) -> Result<&'a Characteristic, PlatformError> {
    let id = parse(wanted)?;
    characteristics
        .iter()
        .find(|characteristic| characteristic.uuid == id)
        .ok_or_else(|| failed(format!("the recorder has no characteristic {wanted}")))
}

fn unsupported(characteristic: &str, what: &str) -> PlatformError {
    failed(format!(
        "the characteristic {characteristic} does not support {what}"
    ))
}

fn malformed() -> PlatformError {
    failed("the recorder sent a malformed ATT response")
}

fn refused(code: u8) -> PlatformError {
    failed(match code {
        0x05 | 0x08 | 0x0c | 0x0f => {
            format!("the recorder wants a pairing or an encrypted link (ATT error {code:#04x})")
        }
        _ => format!("the recorder refused the request (ATT error {code:#04x})"),
    })
}

pub(crate) fn parse(text: &str) -> Result<Uuid, PlatformError> {
    Uuid::parse_str(text).map_err(|_| failed(format!("{text} is not a UUID")))
}

/// The full form of a UUID that the Bluetooth SIG assigned.
const fn short(id: u16) -> Uuid {
    Uuid::from_u128(0x0000_0000_0000_1000_8000_0080_5f9b_34fb | (id as u128) << 96)
}

fn uuid(bytes: &[u8]) -> Option<Uuid> {
    match bytes.len() {
        2 => word(bytes, 0).map(short),
        _ => Some(Uuid::from_u128(u128::from_le_bytes(bytes.try_into().ok()?))),
    }
}

fn packet(opcode: u8, words: &[u16]) -> Vec<u8> {
    let mut pdu = vec![opcode];
    pdu.extend(words.iter().flat_map(|value| value.to_le_bytes()));
    pdu
}

fn word(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*data.get(at)?, *data.get(at + 1)?]))
}

#[cfg(test)]
mod tests;
