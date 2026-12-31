//! The access point, and the messages over its one connection.
//!
//! Everything here was measured on a Note Pro with firmware V67585, unless a
//! comment says otherwise.

use std::time::Duration;

use recorders_plaud::testing::{
    Cipher,
    pdu::{self, Pdu},
    wire,
};
use serde_json::{Value, json};

use super::NotePro;

/// The data in one message.
const CHUNK: usize = 8624;
/// The messages with data that one poll returns at most.
const MESSAGES_PER_POLL: usize = 8;
const HELLO_PERIOD: Duration = Duration::from_secs(1);
const REPORT_PERIOD: Duration = Duration::from_secs(5);
/// How long the access point needs to close. An event follows. Until then, the
/// recorder refuses to turn it on again.
const CLOSED_AFTER: Duration = Duration::from_millis(1500);
/// The versions that the recorder sends and accepts.
const VERSIONS: (u8, u8) = (2, 1);

/// What goes wrong with one message of recording data over Wi-Fi.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WifiFault {
    /// It gets lost, and the next one follows.
    Lose,
    /// One of its bits flips.
    Damage,
    /// Neither it nor any later data arrives. The connection stays open, and
    /// the recorder goes on reporting its battery.
    Stall,
    /// It and everything after it arrive this much later.
    Delay(Duration),
    /// The connection breaks.
    Disconnect,
    /// The access point turns itself off.
    TurnOff,
    /// Somebody presses the button. The transfer goes on.
    PressButton,
    /// The Bluetooth link breaks. The transfer goes on.
    DropLink,
}

struct Transfer {
    id: u32,
    offset: usize,
    end: usize,
    /// Nothing is sent before.
    resumes_at: Duration,
}

struct Connection {
    cipher: Cipher,
    /// The phone named the owner's account.
    is_open: bool,
    next_report: Duration,
    transfer: Option<Transfer>,
    /// Encrypted messages for the phone, without the recording data.
    sent: Vec<Vec<u8>>,
}

impl Connection {
    fn seal(&mut self, message: &Pdu) -> Option<Vec<u8>> {
        let mut message = message.encode().ok()?;
        message[3] = VERSIONS.0;
        self.cipher.seal(&message).ok()
    }

    fn send(&mut self, command: u16, fields: Value) {
        let message = self.seal(&Pdu::new(command, fields));
        self.sent.extend(message);
    }
}

pub(super) struct AccessPoint {
    password: String,
    /// When phones can see the network.
    up_at: Duration,
    /// Has the keys of the Bluetooth session that turned it on.
    cipher: Cipher,
    connection: Option<Connection>,
}

impl NotePro {
    /// Command 10. The phone chooses the password.
    pub(super) fn open_wifi(&mut self, now: Duration, payload: &[u8]) {
        let cipher = self.link.as_ref().and_then(|link| link.wifi_cipher());
        let ([0, password @ ..], Some(cipher)) = (payload, cipher) else {
            return;
        };
        let Some(password) = str::from_utf8(password).ok().filter(|text| text.len() == 8) else {
            return;
        };
        if self.access_point.is_some() || now < self.wifi_closed_at {
            self.send(10, &[4]);
            return;
        }
        self.is_slow = self.options.slows_link;
        let up_at = now + self.options.wifi_start;
        let reply = [&[0], password.as_bytes()].concat();
        self.send(10, &reply);
        self.scheduled.push((up_at, wire::frame(10, &reply)));
        self.access_point = Some(AccessPoint {
            password: password.into(),
            up_at,
            cipher,
            connection: None,
        });
    }

    /// Command 13.
    pub(super) fn close_wifi(&mut self, now: Duration) {
        let was_on = self.turn_wifi_off(now);
        self.send(13, &[u8::from(!was_on)]);
    }

    /// Turns the access point off, as the recorder also does by itself when
    /// nobody uses it. How long it waits then was not measured, so a test has
    /// to say when. Returns whether it was on.
    pub fn turn_wifi_off(&mut self, now: Duration) -> bool {
        let Some(access_point) = self.access_point.take() else {
            return false;
        };
        if now < access_point.up_at {
            // Inferred: a network that never came up is not reported.
            self.scheduled
                .retain(|(_, frame)| wire::command_of(frame) != Some(10));
        }
        let closed = wire::frame(wire::WIFI_CLOSED, &[0; 4]);
        self.wifi_closed_at = now + CLOSED_AFTER;
        self.scheduled.push((self.wifi_closed_at, closed));
        true
    }

    /// Whether the access point is on, or starts.
    pub fn is_wifi_on(&self) -> bool {
        self.access_point.is_some()
    }

    /// The name and the password of the network, once phones can see it.
    pub(crate) fn network(&self, now: Duration) -> Option<(String, String)> {
        let access_point = self.access_point.as_ref()?;
        let name = format!("Plaud{}", self.options.serial.get(12..)?);
        (now >= access_point.up_at).then(|| (name, access_point.password.clone()))
    }

    /// Applies a fault to a message of recording data over Wi-Fi, `after`
    /// messages from now.
    pub fn fail_wifi_message(&mut self, after: usize, fault: WifiFault) {
        let number = self.wifi_messages + after;
        self.wifi_faults.push_back((number, fault));
    }

    /// The messages that it received over Wi-Fi.
    pub fn received_over_wifi(&self) -> &[Pdu] {
        &self.received_over_wifi
    }

    /// The phone took the recorder's connection.
    pub(crate) fn connect_wifi(&mut self, now: Duration) {
        if let Some(access_point) = &mut self.access_point {
            access_point.connection = Some(Connection {
                cipher: access_point.cipher.for_wifi(),
                is_open: false,
                next_report: now,
                transfer: None,
                sent: Vec::new(),
            });
        }
    }

    fn connection(&mut self) -> Option<&mut Connection> {
        self.access_point.as_mut()?.connection.as_mut()
    }

    /// Takes one message of the phone.
    pub(crate) fn receive_wifi(&mut self, now: Duration, packet: &[u8]) {
        let owner = self.options.account.as_deref().map(wire::hello);
        let Some(connection) = self.connection() else {
            return;
        };
        // Inferred: it ignores what it cannot read, as over Bluetooth.
        let message = connection.cipher.open(packet);
        let message = message.filter(|message| message.get(3) == Some(&VERSIONS.1));
        let Some(message) = message.and_then(|message| Pdu::read(&message).ok()) else {
            return;
        };
        match message.command {
            pdu::HANDSHAKE => {
                let token = message.fields["token"].as_str().map(str::as_bytes);
                let is_owner = owner.is_some_and(|owner| token == Some(&owner[3..]));
                // Not measured: what it says to another account.
                if is_owner && message.number("stamp").is_some() {
                    connection.is_open = true;
                    connection.next_report = now + REPORT_PERIOD;
                    connection.send(pdu::HANDSHAKE, json!({ "status": 0 }));
                }
            }
            // The phone's sign of life.
            pdu::HEARTBEAT => {}
            pdu::FETCH if connection.is_open => self.fetch_over_wifi(&message),
            command => connection.send(pdu::FAILED, json!({ "cmd": command, "code": 3 })),
        }
        self.received_over_wifi.push(message);
    }

    fn fetch_over_wifi(&mut self, message: &Pdu) {
        let [id, start, end] = ["session", "start", "end"].map(|name| message.number(name));
        let file = id.and_then(|id| self.file(id));
        let Some(connection) = self.connection() else {
            return;
        };
        let (Some(id), Some(start), Some(end), Some(file)) = (id, start, end, file) else {
            connection.send(pdu::FETCH, json!({ "status": 10 }));
            return;
        };
        let answer = json!({ "session": id, "status": 0, "crc": 0 });
        connection.send(pdu::FETCH, answer);
        let end = file.len().min(end as usize);
        connection.transfer = Some(Transfer {
            id,
            offset: end.min(start as usize),
            end,
            resumes_at: Duration::ZERO,
        });
    }

    /// Returns the messages that are due, or `None` without a connection.
    pub(crate) fn poll_wifi(&mut self, now: Duration) -> Option<Vec<Vec<u8>>> {
        let (is_charging, percent) = self.battery;
        let connection = self.connection()?;
        if now >= connection.next_report {
            if connection.is_open {
                connection.next_report = now + REPORT_PERIOD;
                let charging = u8::from(is_charging);
                connection.send(
                    pdu::HEARTBEAT,
                    json!({ "charging": charging, "volume": percent, "voltage": 4244 }),
                );
            } else {
                connection.next_report = now + HELLO_PERIOD;
                let token = crate::random::<16>().map(|byte| format!("{byte:02x}"));
                connection.send(pdu::HELLO, json!({ "token": token.concat(), "pVer": 20 }));
            }
        }
        let mut sent = std::mem::take(&mut connection.sent);
        let transfer = connection.transfer.as_ref().map(|transfer| transfer.id);
        if let Some(file) = transfer.and_then(|id| self.file(id)) {
            // A connection that breaks here still delivers what came before.
            let parts = (0..MESSAGES_PER_POLL).filter_map(|_| self.next_part(now, &file));
            sent.extend(parts);
        }
        Some(sent)
    }

    /// Returns the next message with recording data, unless something goes wrong.
    fn next_part(&mut self, now: Duration, file: &[u8]) -> Option<Vec<u8>> {
        let number = self.wifi_messages;
        let due = self.wifi_faults.iter().position(|(at, _)| *at == number);
        let connection = self.access_point.as_mut()?.connection.as_mut()?;
        let transfer = connection.transfer.as_mut()?;
        if now < transfer.resumes_at {
            return None;
        }
        let fault = due.and_then(|index| self.wifi_faults.remove(index));
        let fault = fault.map(|(_, fault)| fault);
        if let Some(WifiFault::Delay(delay)) = fault {
            transfer.resumes_at = now + delay;
            return None;
        }
        let offset = transfer.offset;
        let end = transfer.end.min(offset + CHUNK);
        let is_last = end == transfer.end;
        let part = Pdu {
            command: pdu::DATA,
            fields: json!({
                "session": transfer.id,
                "offset": offset,
                "length": end - offset,
                "last": u8::from(is_last),
            }),
            data: file[offset..end].to_vec(),
        };
        transfer.offset = end;
        if is_last {
            connection.transfer = None;
        }
        self.wifi_messages += 1;
        match fault {
            None | Some(WifiFault::Damage | WifiFault::Delay(_)) => {}
            Some(WifiFault::PressButton) => self.press_button(now),
            Some(WifiFault::DropLink) => self.disconnect(now),
            Some(WifiFault::Lose) => return None,
            Some(WifiFault::Stall) => {
                self.connection()?.transfer = None;
                return None;
            }
            Some(WifiFault::Disconnect) => {
                self.access_point.as_mut()?.connection = None;
                return None;
            }
            Some(WifiFault::TurnOff) => {
                self.turn_wifi_off(now);
                return None;
            }
        }
        let mut message = self.connection()?.seal(&part)?;
        if fault == Some(WifiFault::Damage) {
            *message.last_mut()? ^= 1;
        }
        Some(message)
    }
}
