mod wifi;

use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    time::Duration,
};

use recorders_plaud::testing::{
    Advertised,
    pdu::Pdu,
    wire::{self, FilePacket},
};
use rsa::PublicKey;

use crate::{
    link::Link,
    storage::{Active, Stored},
};

pub use wifi::WifiFault;

/// How long one exchange takes on a slow link.
const SLOW_LINK: Duration = Duration::from_millis(600);
const ENTRIES_PER_PAGE: usize = 7;
const CHUNK: usize = 208;
/// The file packets that one [`NotePro::poll`] returns at most.
const PACKETS_PER_POLL: usize = 16;
/// The recorder drops shorter recordings.
const SHORTEST: Duration = Duration::from_secs(1);

/// How a simulated recorder starts.
#[derive(Clone, Debug)]
pub struct Options {
    /// The owner, or `None` for a new recorder.
    pub account: Option<String>,
    /// 16 digits.
    pub serial: String,
    /// The firmware build.
    pub firmware: u32,
    /// What it answers for its protocol version.
    pub protocol: u16,
    /// The recorder's clock in Unix seconds, until a phone sets it.
    pub time: u32,
    /// Start times in Unix seconds, and durations.
    pub recordings: Vec<(u32, Duration)>,
    /// Keeps the owner's public key, and does not ask for it again.
    pub remembers_key: bool,
    /// Sends every page of the recording list twice.
    pub repeats_list: bool,
    /// From the command to turn the access point on until phones can see it.
    pub wifi_start: Duration,
    /// Once the access point was on, everything over this link arrives later,
    /// as on Linux.
    pub slows_link: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            account: Some("simulated-account".into()),
            serial: "8810000000000001".into(),
            firmware: 67_585,
            protocol: wire::PROTOCOL,
            time: 1_790_000_000,
            recordings: vec![
                (1_789_900_000, Duration::from_secs(12)),
                (1_789_910_000, Duration::from_secs(95)),
                (1_789_920_000, Duration::from_secs(34)),
            ],
            remembers_key: false,
            repeats_list: false,
            wifi_start: Duration::from_millis(2800),
            slows_link: false,
        }
    }
}

/// What goes wrong with one command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandFault {
    /// The recorder does nothing.
    Ignore,
    /// The recorder obeys, but its reply gets lost.
    LoseReply,
    /// The recorder answers with this status instead of obeying. Only for
    /// commands 10, 13, 28, and 30.
    Status(u8),
    /// The recorder changes nothing and answers with what it has. Only for
    /// commands 8 and 107.
    Keep,
    /// The link breaks before the recorder does anything.
    DropLink,
}

/// What goes wrong with one packet of a recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileFault {
    /// It gets lost.
    Lose,
    /// It arrives twice.
    Repeat,
    /// One of its bits flips.
    Damage,
    /// Neither it nor any later packet arrives, and the link stays open.
    Stall,
    /// The recorder gives up the transfer.
    Abort,
    /// Somebody presses the button.
    PressButton,
    /// The link breaks.
    DropLink,
}

/// A command that the recorder received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Received {
    /// The command number.
    pub command: u16,
    /// Its payload.
    pub payload: Vec<u8>,
}

struct Transfer {
    id: u32,
    offset: usize,
    /// `None` for as long as the recording grows.
    end: Option<usize>,
}

/// A simulated Plaud Note Pro with firmware V67585.
///
/// Every method that depends on the time takes it as the time since the
/// recorder was made. Times must not go backwards.
pub struct NotePro {
    options: Options,
    name: String,
    battery: (bool, u8),
    usb_disk: bool,
    refusal: Option<u8>,
    settings: BTreeMap<u16, u32>,
    recordings: BTreeMap<u32, Stored>,
    active: Option<Active>,
    /// The owner's key, with which it encrypts recordings.
    key: Option<PublicKey>,
    /// The clock that a phone set, and when.
    set_clock: Option<(u32, Duration)>,
    link: Option<Link>,
    /// When it closes the link, unless the phone does something.
    deadline: Option<Duration>,
    transfer: Option<Transfer>,
    command_faults: Vec<(u16, CommandFault)>,
    file_faults: VecDeque<(usize, FileFault)>,
    file_packets: usize,
    muted: bool,
    received: Vec<Received>,
    access_point: Option<wifi::AccessPoint>,
    /// When the last access point has closed.
    wifi_closed_at: Duration,
    is_slow: bool,
    /// When the notifications that wait on a slow link arrive.
    arrival: Option<Duration>,
    /// Command frames that it sends later.
    scheduled: Vec<(Duration, Vec<u8>)>,
    wifi_faults: VecDeque<(usize, WifiFault)>,
    /// How many messages with recording data it made.
    wifi_messages: usize,
    received_over_wifi: Vec<Pdu>,
}

impl NotePro {
    /// How long a new link waits for an account.
    pub const ACCOUNT_LIMIT: Duration = Duration::from_secs(15);
    /// How long the recorder waits for the answer to event 138.
    pub const ANSWER_LIMIT: Duration = Duration::from_secs(10);

    /// Makes a recorder.
    pub fn new(options: Options) -> Self {
        let recordings = options.recordings.iter();
        Self {
            name: "Plaud Note Pro".into(),
            battery: (false, 82),
            usb_disk: false,
            refusal: None,
            settings: [wire::FIND_MY, wire::BATTERY_MODE, wire::BEACON]
                .map(|setting| (setting, 0))
                .into(),
            recordings: recordings
                .map(|&(id, duration)| (id, Stored::new(duration)))
                .collect(),
            active: None,
            key: None,
            set_clock: None,
            link: None,
            deadline: None,
            transfer: None,
            command_faults: Vec::new(),
            file_faults: VecDeque::new(),
            file_packets: 0,
            muted: false,
            received: Vec::new(),
            access_point: None,
            wifi_closed_at: Duration::ZERO,
            is_slow: false,
            arrival: None,
            scheduled: Vec::new(),
            wifi_faults: VecDeque::new(),
            wifi_messages: 0,
            received_over_wifi: Vec::new(),
            options,
        }
    }

    // What the radio does.

    /// The manufacturer data after the company id. It does not advertise while
    /// a phone is connected.
    pub fn advertisement(&self) -> Option<Vec<u8>> {
        let advertised = Advertised {
            serial: self.options.serial.clone(),
            project: 881,
            firmware: self.options.firmware,
            bound: Some(self.options.account.is_some()),
        };
        self.link.is_none().then(|| advertised.encode()).flatten()
    }

    /// Accepts a link. Returns whether it was free.
    pub fn connect(&mut self, now: Duration) -> bool {
        self.expire(now);
        if self.link.is_some() {
            return false;
        }
        self.link = Some(Link::new());
        self.deadline = Some(now + Self::ACCOUNT_LIMIT);
        true
    }

    /// Whether a phone is connected.
    pub fn is_connected(&self) -> bool {
        self.link.is_some()
    }

    /// Ends the link. A paused recording ends with it. The access point stays on.
    pub fn disconnect(&mut self, now: Duration) {
        self.link = None;
        self.deadline = None;
        self.transfer = None;
        self.scheduled.clear();
        self.is_slow = false;
        self.arrival = None;
        if self.active.as_ref().is_some_and(Active::is_paused) {
            self.finish(now);
        }
    }

    /// Takes one value written to the write characteristic.
    pub fn write(&mut self, now: Duration, packet: &[u8]) {
        self.expire(now);
        let known = self.key.as_ref().filter(|_| self.options.remembers_key);
        let Some(link) = &mut self.link else { return };
        let Some(frame) = link.receive(packet, known) else {
            return;
        };
        if let Some(command) = wire::command_of(&frame) {
            self.receive(now, command, &frame[3..]);
        }
    }

    /// Returns the notifications that are due.
    pub fn poll(&mut self, now: Duration) -> Vec<Vec<u8>> {
        self.expire(now);
        for (_, frame) in self
            .scheduled
            .extract_if(.., |(at, _)| *at <= now)
            .collect::<Vec<_>>()
        {
            self.send_frame(&frame);
        }
        self.send_file(now);
        if self.is_slow && self.link.as_ref().is_some_and(|link| !link.sent.is_empty()) {
            if now < *self.arrival.get_or_insert(now + SLOW_LINK) {
                return Vec::new();
            }
            self.arrival = None;
        }
        let link = self.link.as_mut();
        link.map(|link| std::mem::take(&mut link.sent))
            .unwrap_or_default()
    }

    /// When [`poll`](Self::poll) has more to do without a new write.
    pub fn next_poll(&self, now: Duration) -> Option<Duration> {
        let page = match &self.transfer {
            Some(Transfer { end: Some(_), .. }) => Some(now),
            Some(_) => self
                .active
                .as_ref()
                .and_then(|active| active.next_page(now)),
            None => None,
        };
        let scheduled = self.scheduled.iter().map(|(at, _)| *at);
        let others = self.deadline.into_iter().chain(self.arrival);
        page.into_iter().chain(others).chain(scheduled).min()
    }

    fn expire(&mut self, now: Duration) {
        if self.deadline.is_some_and(|deadline| now >= deadline) {
            self.disconnect(now);
        }
    }

    // What a person does.

    /// Starts or stops a recording with the button.
    pub fn press_button(&mut self, now: Duration) {
        if self.active.is_some() {
            self.stop(now, 1);
        } else {
            self.start(now);
        }
    }

    /// Changes the charge and the charger, and tells a connected phone.
    pub fn set_battery(&mut self, charging: bool, percent: u8) {
        self.battery = (charging, percent);
        self.send(9, &[u8::from(charging), percent]);
    }

    /// Lets a computer use its USB disk, or stops that.
    pub fn set_usb_disk(&mut self, in_use: bool) {
        self.usb_disk = in_use;
    }

    /// Refuses to start or resume with this status: 1 when full, 3 without a
    /// microphone, 7 with an empty battery, 8 during an update.
    pub fn set_refusal(&mut self, status: Option<u8>) {
        self.refusal = status;
    }

    /// Restarts it. A recording is saved first.
    pub fn restart(&mut self, now: Duration) {
        self.finish(now);
        self.disconnect(now);
        self.access_point = None;
    }

    /// Adds a finished recording.
    pub fn add_recording(&mut self, started_at: u32, duration: Duration) {
        self.recordings.insert(started_at, Stored::new(duration));
    }

    // What goes wrong.

    /// Applies a fault to the next command with this number. Faults for the
    /// same number apply one after another.
    pub fn fail_command(&mut self, command: u16, fault: CommandFault) {
        self.command_faults.push((command, fault));
    }

    /// Applies a fault to a packet of recording data, `after` packets from now.
    pub fn fail_file_packet(&mut self, after: usize, fault: FileFault) {
        self.file_faults
            .push_back((self.file_packets + after, fault));
    }

    /// Forgets a setting, as if the firmware never had it.
    pub fn remove_setting(&mut self, setting: u16) {
        self.settings.remove(&setting);
    }

    // What a test looks at.

    /// The owner, padded the way a phone sends it.
    pub fn account(&self) -> Option<&str> {
        self.options.account.as_deref()
    }

    /// The running or paused recording, and whether it is paused.
    pub fn active(&self) -> Option<(u32, bool)> {
        let active = self.active.as_ref();
        active.map(|active| (active.id, active.is_paused()))
    }

    /// The ids of the finished recordings, oldest first.
    pub fn recordings(&self) -> Vec<u32> {
        self.recordings.keys().copied().collect()
    }

    /// The encrypted file of a recording. Its key comes with the first connection.
    pub fn file(&mut self, id: u32) -> Option<Arc<Vec<u8>>> {
        let account = self.options.account.as_deref()?;
        let stored = self.recordings.get_mut(&id)?;
        Some(stored.file(account, self.key.as_ref()?))
    }

    /// The name that it shows.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The value of a setting.
    pub fn setting(&self, setting: u16) -> Option<u32> {
        self.settings.get(&setting).copied()
    }

    /// The recorder's clock in Unix seconds.
    pub fn time(&self, now: Duration) -> u32 {
        let (time, since) = self
            .set_clock
            .unwrap_or((self.options.time, Duration::ZERO));
        time + now.saturating_sub(since).as_secs() as u32
    }

    /// The commands that it received.
    pub fn received(&self) -> &[Received] {
        &self.received
    }

    // The protocol.

    fn send(&mut self, command: u16, payload: &[u8]) {
        self.send_frame(&wire::frame(command, payload));
    }

    fn send_frame(&mut self, frame: &[u8]) {
        if let Some(link) = &mut self.link
            && !self.muted
        {
            link.send(frame);
        }
    }

    fn receive(&mut self, now: Duration, command: u16, payload: &[u8]) {
        self.received.push(Received {
            command,
            payload: payload.to_vec(),
        });
        let mut faults = self.command_faults.iter();
        let fault = faults.position(|(failing, _)| *failing == command);
        match fault.map(|index| self.command_faults.remove(index).1) {
            None => self.obey(now, command, payload),
            Some(CommandFault::Ignore) => {}
            Some(CommandFault::DropLink) => self.disconnect(now),
            Some(CommandFault::Keep) if command == 107 => self.obey(now, 108, &[]),
            Some(CommandFault::Keep) => {
                let setting = payload.get(1..3).unwrap_or_default();
                self.obey(now, command, &[&[1], setting].concat());
            }
            Some(CommandFault::LoseReply) => {
                self.muted = true;
                self.obey(now, command, payload);
                self.muted = false;
            }
            Some(CommandFault::Status(status)) if matches!(command, 10 | 13) => {
                self.send(command, &[status]);
            }
            Some(CommandFault::Status(status)) => {
                let mut reply = id_of(payload, 0).to_le_bytes().to_vec();
                reply.push(status);
                self.send(if command == 30 { 31 } else { command }, &reply);
            }
        }
    }

    fn obey(&mut self, now: Duration, command: u16, payload: &[u8]) {
        if command == 1 {
            self.accept(now, payload);
            return;
        }
        if !self.link.as_ref().is_some_and(|link| link.is_open) {
            return;
        }
        match command {
            3 => {
                let active = self.active.as_ref().map_or(0, |active| active.id);
                let state = if active == 0 { 1u32 } else { 4099 };
                let mut reply = state.to_le_bytes().to_vec();
                reply.extend([1, 0, 0, 1]);
                reply.extend(active.to_le_bytes());
                reply.push(1);
                self.send(3, &reply);
            }
            4 => {
                self.set_clock = Some((id_of(payload, 0), now));
                self.send(4, payload);
            }
            6 => {
                let sizes = [62_000_000_000u64, 62_541_529_088, 374_788_000];
                self.send(6, &sizes.map(u64::to_le_bytes).concat());
            }
            8 => self.setting_command(payload),
            9 => self.send(9, &[u8::from(self.battery.0), self.battery.1]),
            10 => self.open_wifi(now, payload),
            13 => self.close_wifi(now),
            20 => self.start(now),
            21 => self.pause(now, id_of(payload, 0)),
            22 => self.resume(now, id_of(payload, 0)),
            23 => self.stop(now, 2),
            26 => self.list(id_of(payload, 0)),
            28 if now < self.wifi_closed_at => {
                // It accepts, and drops the transfer when the access point is off.
                let id = id_of(payload, 0).to_le_bytes();
                self.send(28, &[id[0], id[1], id[2], id[3], 0]);
                self.send(30, &[]);
            }
            28 => self.start_transfer(payload),
            29 => {
                self.abort_transfer();
                self.send(30, &[]);
            }
            30 => {
                let id = id_of(payload, 0);
                let is_active = self.active.as_ref().is_some_and(|active| active.id == id);
                if !is_active {
                    self.recordings.remove(&id);
                }
                let mut reply = id.to_le_bytes().to_vec();
                reply.push(u8::from(is_active));
                self.send(31, &reply);
            }
            103 => self.send(103, payload),
            107 | 108 => {
                if command == 107 && self.active.is_none() {
                    let name = payload.split(|&byte| byte == 0).next();
                    self.name = String::from_utf8_lossy(name.unwrap_or_default()).into_owned();
                }
                let mut reply = self.name.clone().into_bytes();
                reply.resize(32, 0);
                self.send(108, &reply);
            }
            wire::RESET_FIND_MY => {
                self.settings.insert(wire::FIND_MY, 0);
                self.restart(now);
            }
            wire::PRESENCE if payload == [0xff, 8] => self.deadline = None,
            // It ignores what it does not know.
            _ => {}
        }
    }

    /// Accepts the owner's account, and any account when it has no owner.
    fn accept(&mut self, now: Duration, payload: &[u8]) {
        let owner = self.options.account.as_deref().map(wire::hello);
        if payload.len() != 35 || owner.is_some_and(|owner| owner != payload) {
            return;
        }
        let Some(link) = &mut self.link else { return };
        link.is_open = true;
        self.key = link.key().cloned();
        if self.options.account.is_none() {
            let account = String::from_utf8_lossy(&payload[3..]).into_owned();
            self.options.account = Some(account);
        }
        self.deadline = Some(now + Self::ANSWER_LIMIT);
        let mut reply = vec![0];
        reply.extend(self.options.protocol.to_le_bytes());
        reply.extend([9, 0, 1, 1, 0, 1, b'V']);
        reply.extend(&self.options.firmware.to_le_bytes()[..3]);
        self.send(1, &reply);
        self.send(wire::PRESENCE, &0x1ff_u32.to_le_bytes());
    }

    fn setting_command(&mut self, payload: &[u8]) {
        let [kind, low, high, value @ ..] = payload else {
            return;
        };
        let setting = u16::from_le_bytes([*low, *high]);
        let stored = self.settings.get_mut(&setting);
        let value = stored.map_or(u32::MAX, |stored| {
            if *kind == 2 {
                *stored = id_of(value, 0);
            }
            *stored
        });
        let mut reply = vec![*low, *high];
        reply.extend(value.to_le_bytes());
        self.send(8, &reply);
    }

    fn send_changed(&mut self, now: Duration, command: u16, id: u32, status: u8) {
        let duration = self.active.as_ref().map(|active| active.duration(now));
        let bytes = duration.unwrap_or_default().as_millis() as u32 / 20 * 30;
        let mut reply = [id.to_le_bytes(), bytes.to_le_bytes()].concat();
        reply.extend([status, 1]);
        self.send(command, &reply);
    }

    fn start(&mut self, now: Duration) {
        let status = match (&self.active, self.refusal) {
            _ if self.usb_disk => 2,
            (Some(_), _) => 4,
            (None, Some(status)) => status,
            (None, None) => 0,
        };
        if status == 0 {
            let mut id = self.time(now);
            while self.recordings.contains_key(&id) {
                id += 1;
            }
            self.active = Some(Active::new(id, now));
        }
        // Every attempt to record stops a transfer.
        self.abort_transfer();
        let id = self.active.as_ref().map_or(0, |active| active.id);
        self.send_changed(now, 20, id, status);
    }

    fn pause(&mut self, now: Duration, id: u32) {
        let status = match &mut self.active {
            None => 3,
            Some(active) if active.id != id => 2,
            Some(active) if active.is_paused() => 1,
            Some(active) => {
                active.pause(now);
                0
            }
        };
        if status == 0 {
            self.abort_transfer();
        }
        self.send_changed(now, 21, id, status);
    }

    fn resume(&mut self, now: Duration, id: u32) {
        let status = match &mut self.active {
            Some(active) if active.id == id && active.is_paused() => {
                let status = self.refusal.unwrap_or(0);
                if status == 0 {
                    active.resume(now);
                }
                status
            }
            _ => 6,
        };
        self.send_changed(now, 22, id, status);
    }

    fn stop(&mut self, now: Duration, reason: u8) {
        self.abort_transfer();
        let id = self.finish(now).unwrap_or(0);
        let file = self.file(id);
        let mut reply = id.to_le_bytes().to_vec();
        reply.extend([reason, u8::from(file.is_some())]);
        let bytes = file.map_or(0, |file| file.len() as u32);
        reply.extend(bytes.to_le_bytes());
        self.send(23, &reply);
    }

    /// Saves the active recording, unless it is too short.
    fn finish(&mut self, now: Duration) -> Option<u32> {
        let active = self.active.take()?;
        let id = active.id;
        if active.duration(now) >= SHORTEST {
            self.recordings.insert(id, active.finish(now));
        }
        Some(id)
    }

    fn list(&mut self, request: u32) {
        if self.active.is_some() || self.usb_disk {
            return;
        }
        let ids = self.recordings();
        for index in (0..ids.len().max(1)).step_by(ENTRIES_PER_PAGE) {
            let mut reply = request.to_le_bytes().to_vec();
            reply.extend((ids.len() as u16).to_le_bytes());
            reply.extend((index as u16).to_le_bytes());
            for &id in ids.iter().skip(index).take(ENTRIES_PER_PAGE) {
                let bytes = self.file(id).map_or(0, |file| file.len() as u32);
                reply.extend(id.to_le_bytes());
                reply.extend(bytes.to_le_bytes());
                reply.extend([0, 1]);
            }
            for _ in 0..1 + usize::from(self.options.repeats_list) {
                self.send(26, &reply);
            }
        }
    }

    fn start_transfer(&mut self, payload: &[u8]) {
        let (id, start, end) = (id_of(payload, 0), id_of(payload, 4), id_of(payload, 8));
        let is_active = self.active.as_ref().is_some_and(|active| active.id == id);
        let end = match self.file(id) {
            None if is_active => None,
            None => {
                let mut reply = id.to_le_bytes().to_vec();
                reply.push(2);
                self.send(28, &reply);
                return;
            }
            Some(file) if end == 0 => Some(file.len()),
            Some(file) => Some(file.len().min(end as usize)),
        };
        let mut reply = id.to_le_bytes().to_vec();
        reply.push(0);
        self.send(28, &reply);
        self.transfer = Some(Transfer {
            id,
            offset: start as usize,
            end,
        });
    }

    fn abort_transfer(&mut self) {
        if self.transfer.take().is_some() {
            self.send_frame(&FilePacket::End { complete: false }.encode());
        }
    }

    fn send_file(&mut self, now: Duration) {
        let Some(Transfer { id, .. }) = self.transfer else {
            return;
        };
        let account = self.options.account.as_deref();
        let file = match (&mut self.active, account.zip(self.key.as_ref())) {
            (Some(active), Some((account, key))) if active.id == id => {
                active.file(account, key, now)
            }
            _ => self.file(id).unwrap_or_default(),
        };
        for _ in 0..PACKETS_PER_POLL {
            let Some(transfer) = &mut self.transfer else {
                return;
            };
            let end = transfer.end.unwrap_or(file.len());
            if transfer.offset >= end {
                if transfer.end.is_some() {
                    self.transfer = None;
                    self.send_frame(&FilePacket::End { complete: true }.encode());
                    self.send_frame(&FilePacket::Done { id }.encode());
                }
                return;
            }
            let offset = transfer.offset;
            let data = file[offset..end.min(offset + CHUNK)].to_vec();
            transfer.offset += data.len();
            self.send_data(now, id, offset as u32, data);
        }
    }

    fn send_data(&mut self, now: Duration, id: u32, offset: u32, mut data: Vec<u8>) {
        let number = self.file_packets;
        self.file_packets += 1;
        let due = self.file_faults.iter().position(|(at, _)| *at == number);
        let fault = due.and_then(|index| self.file_faults.remove(index));
        let mut copies = 1;
        match fault.map(|(_, fault)| fault) {
            None => {}
            Some(FileFault::Lose) => copies = 0,
            Some(FileFault::Repeat) => copies = 2,
            Some(FileFault::Damage) => data[0] ^= 1,
            Some(FileFault::Stall) => {
                self.transfer = None;
                return;
            }
            Some(FileFault::Abort) => return self.abort_transfer(),
            Some(FileFault::PressButton) => return self.press_button(now),
            Some(FileFault::DropLink) => return self.disconnect(now),
        }
        let packet = FilePacket::Data { id, offset, data }.encode();
        for _ in 0..copies {
            self.send_frame(&packet);
        }
    }
}

fn id_of(payload: &[u8], at: usize) -> u32 {
    let bytes = payload
        .get(at..at + 4)
        .and_then(|bytes| bytes.try_into().ok());
    bytes.map_or(0, u32::from_le_bytes)
}
