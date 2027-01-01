use std::{collections::VecDeque, io, sync::Arc, time::Duration};

use aes::Aes128;
use cbc::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::NoPadding};
use serde_json::{Value, json};

use crate::AccessPoint;

/// The app key of [`Keys::default`].
pub const TEST_APP_KEY: &str = "0123456789abcdef";
/// The AES key of [`Keys::default`].
pub const TEST_AES_KEY_HEX: &str = "000102030405060708090a0b0c0d0e0f";
/// The name of the access point. The driver accepts a loopback address only
/// with this one.
pub const TEST_SSID: &str = "Note-Emulator";
/// The passphrase of the access point.
pub const TEST_PASSWORD: &str = "note-emulator";

const PACKET_MS: u64 = 20;
const PACKET_BYTES: usize = 40;
/// A live notification has two packets.
const BURST: usize = 2;
const FORMAT: u32 = 1_084_752_896;
/// An application that does not authenticate loses the link.
const APPROVAL_LIMIT: Duration = Duration::from_secs(20);
/// The recorder acts alone when the application does not repeat a button press.
const ECHO_LIMIT: Duration = Duration::from_secs(1);
/// When the simulated time starts, in Unix seconds.
const EPOCH: u64 = 1_700_000_000;
const MAX_LOG: usize = 100_000;
const TONE: &[u8] = include_bytes!("../fixtures/tone.opuspackets");

/// A second of a tone, repeated: `packets` mono Opus packets of 20 ms and 40 bytes.
pub fn tone(packets: usize) -> Vec<u8> {
    let tone = TONE.iter().copied().cycle();
    tone.take(packets * PACKET_BYTES).collect()
}

/// The keys that the recorder accepts.
#[derive(Clone)]
pub struct Keys {
    /// The text that an application has to encrypt.
    pub app: [u8; 16],
    /// The key that it has to use.
    pub aes: [u8; 16],
}

impl Default for Keys {
    fn default() -> Self {
        Self {
            app: *b"0123456789abcdef",
            aes: std::array::from_fn(|index| index as u8),
        }
    }
}

impl Keys {
    fn approve(&self, payload: &[u8]) -> bool {
        let Some((iv, block)) = payload.split_first_chunk::<16>() else {
            return false;
        };
        let mut block = block.to_vec();
        cbc::Decryptor::<Aes128>::new(&self.aes.into(), iv.into())
            .decrypt_padded::<NoPadding>(&mut block)
            .is_ok_and(|plain| plain == self.app)
    }
}

/// A finished recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stored {
    /// The file name.
    pub name: String,
    /// Raw Opus packets.
    pub bytes: Arc<[u8]>,
    /// Unix seconds.
    pub start: u64,
    /// Unix seconds.
    pub end: u64,
}

impl Stored {
    /// A recording of a tone. It takes 20 ms per packet.
    pub fn tone(name: &str, packets: usize) -> Self {
        Self {
            name: name.into(),
            bytes: tone(packets).into(),
            start: EPOCH,
            end: EPOCH + (packets as u64 * PACKET_MS).div_ceil(1000),
        }
    }
}

/// How a [`Note`] starts.
#[derive(Clone)]
pub struct Options {
    /// The keys that it accepts.
    pub keys: Keys,
    /// The hardware address.
    pub address: [u8; 6],
    /// The advertised model code.
    pub sku: [u8; 3],
    /// The advertised protocol version.
    pub protocol: u8,
    /// Whether it has an owner. Without one, it does not record.
    pub registered: bool,
    /// The battery level.
    pub battery: u8,
    /// The storage in units of 1,024 bytes.
    pub capacity_kb: u64,
    /// The recordings that it has already.
    pub recordings: Vec<Stored>,
    /// What the microphone hears: mono Opus packets of 20 ms and 40 bytes.
    pub microphone: Vec<u8>,
    /// The largest write and notification.
    pub max_write: usize,
    /// The size of a file packet over Bluetooth.
    pub bluetooth_packet: usize,
    /// The size of a file packet over Wi-Fi.
    pub wifi_packet: usize,
    /// Whether the advertisement reports Wi-Fi support.
    pub advertises_wifi: bool,
    /// Whether the access point displaces Bluetooth, as on the real recorder.
    pub wifi_drops_link: bool,
    /// How long an access point without a client stays on.
    pub unused_wifi_limit: Duration,
    /// Whether the listing has checksums.
    pub lists_crc: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            keys: Keys::default(),
            address: [2, 0, 0, 0, 0, 1],
            sku: *b"602",
            protocol: 24,
            registered: true,
            battery: 87,
            capacity_kb: 1_000_000,
            recordings: Vec::new(),
            microphone: TONE.to_vec(),
            max_write: 244,
            bluetooth_packet: 1024,
            wifi_packet: 8192,
            advertises_wifi: true,
            wifi_drops_link: true,
            unused_wifi_limit: Duration::from_secs(90),
            lists_crc: true,
        }
    }
}

/// A pause within a message.
#[derive(Clone, Debug)]
pub struct Pause {
    /// How the message starts.
    pub message: String,
    /// How many bytes arrive before the pause.
    pub after: usize,
    /// How long the rest takes. `None` loses it.
    pub duration: Option<Duration>,
}

/// What goes wrong. Counters count down to 0.
#[derive(Clone, Debug, Default)]
pub struct Faults {
    /// Recording commands that it does not hear.
    pub ignored_record_commands: usize,
    /// File requests that it does not hear.
    pub ignored_file_requests: usize,
    /// File packets that arrive with another byte than was sent.
    pub damaged_file_packets: usize,
    /// File packets after which the one before is sent again first.
    pub duplicate_file_packets: usize,
    /// File packets, over both radios, with wrong bytes and a CRC that fits them.
    pub altered_packets: usize,
    /// The same three over Wi-Fi.
    pub ignored_wifi_requests: usize,
    /// File packets over Wi-Fi that arrive with another byte than was sent.
    pub damaged_wifi_packets: usize,
    /// Closes the socket after this many packets of a request.
    pub disconnect_wifi_after: Option<usize>,
    /// Sends nothing after this many packets of a request.
    pub stall_wifi_after: Option<usize>,
    /// Ignores the commands that turn the access point off.
    pub keeps_wifi_on: bool,
    /// Gives the files other numbers when the access point turns off.
    pub renumbers_after_wifi: bool,
    /// Records, but sends no live audio.
    pub mute: bool,
    /// Commands that it follows without an answer.
    pub silent: Vec<&'static str>,
    /// Commands whose arrival costs the link. It follows them first.
    pub drops_link_at: Option<&'static str>,
    /// Pauses within a message, each once.
    pub pauses: Vec<Pause>,
}

/// Counts a fault down. Returns whether it happens now.
pub(crate) fn take(count: &mut usize) -> bool {
    let happens = *count > 0;
    *count -= usize::from(happens);
    happens
}

/// What a button or a command does to a recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Finish it.
    Stop = 0,
    /// Begin a new one.
    Start = 1,
    /// Interrupt it.
    Pause = 2,
    /// Continue it.
    Resume = 3,
}

impl Action {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "0" => Some(Self::Stop),
            "1" => Some(Self::Start),
            "2" => Some(Self::Pause),
            "3" => Some(Self::Resume),
            _ => None,
        }
    }
}

/// Something that happened to the recorder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// An application connected.
    Connected,
    /// The link ended.
    Disconnected,
    /// An application sent a key.
    Authenticated {
        /// Whether it was the right one.
        accepted: bool,
    },
    /// A command arrived over Bluetooth. Its payload is left out when it is binary.
    Command(String),
    /// A command arrived over Wi-Fi.
    WifiCommand(String),
    /// A recording changed.
    Recording {
        /// What happened to it.
        action: Action,
        /// Its file.
        file: String,
    },
    /// The access point turned on or off.
    Wifi {
        /// Whether it is on now.
        on: bool,
    },
}

struct Take {
    name: String,
    serial: u64,
    start: u64,
    bytes: Vec<u8>,
    /// Since when it records, and how many packets it had then.
    running: Option<(Duration, usize)>,
}

struct Link {
    approved: bool,
    since: Duration,
    /// Ends when the outbox is empty.
    is_closing: bool,
    /// What to send, and when.
    outbox: VecDeque<(Duration, Vec<u8>)>,
}

/// What the last `getlist` announced. File numbers refer to it.
struct Listing {
    files: Vec<Stored>,
    bytes: Vec<u8>,
}

struct Wifi {
    point: AccessPoint,
    clients: usize,
    unused_since: Duration,
}

/// The device model. The caller moves its bytes, and tells it the time with
/// [`advance`](Self::advance) before every other call.
pub struct Note {
    /// What goes wrong from now on.
    pub faults: Faults,
    /// The battery level.
    pub battery: u8,
    pub(crate) options: Options,
    now: Duration,
    /// What the application set the clock to, minus the simulated time.
    clock_offset: i64,
    files: Vec<Stored>,
    listing: Option<Listing>,
    first_number: usize,
    /// The last file packet over Bluetooth, and whether packets before it were
    /// left out.
    position: (usize, bool),
    serial: u64,
    recording: Option<Take>,
    pressed: Option<(Action, Duration)>,
    link: Option<Link>,
    wifi: Option<Wifi>,
    log: VecDeque<Entry>,
}

impl Note {
    /// Starts a recorder at the time 0.
    pub fn new(options: Options) -> Self {
        assert!(options.max_write > 0 && options.bluetooth_packet > 0 && options.wifi_packet > 0);
        assert!(
            !options.microphone.is_empty() && options.microphone.len().is_multiple_of(PACKET_BYTES)
        );
        Self {
            faults: Faults::default(),
            battery: options.battery,
            now: Duration::ZERO,
            clock_offset: 0,
            files: options.recordings.clone(),
            listing: None,
            first_number: 0,
            position: (0, false),
            serial: 0,
            recording: None,
            pressed: None,
            link: None,
            wifi: None,
            log: VecDeque::new(),
            options,
        }
    }

    /// The manufacturer data that it advertises, with the company identifier.
    /// It does not advertise while it is connected or its access point is on.
    pub fn advertisement(&self) -> Option<[u8; 25]> {
        if self.link.is_some() || self.is_radio_taken() {
            return None;
        }
        let mut data = *b"602\0\0\0\0\0\0GSPKHW\0\xd2\x46\0\0\x18A1NV";
        data[..3].copy_from_slice(&self.options.sku);
        data[3..9].copy_from_slice(&self.options.address);
        data[15] = if self.options.registered { 0x40 } else { 0 };
        if !self.options.advertises_wifi {
            data[17] = 0;
        }
        data[20] = self.options.protocol;
        Some(data)
    }

    fn is_radio_taken(&self) -> bool {
        self.wifi.is_some() && self.options.wifi_drops_link
    }

    /// Accepts a link, unless there is one or the access point is on.
    pub fn connect(&mut self) -> bool {
        if self.link.is_some() || self.is_radio_taken() {
            return false;
        }
        self.link = Some(Link {
            approved: false,
            since: self.now,
            is_closing: false,
            outbox: VecDeque::new(),
        });
        self.note(Entry::Connected);
        true
    }

    /// Closes the link, from either side.
    pub fn disconnect(&mut self) {
        if self.link.take().is_some() {
            self.note(Entry::Disconnected);
        }
    }

    /// Whether an application is connected.
    pub fn is_connected(&self) -> bool {
        self.link.is_some()
    }

    /// Whether the access point is on.
    pub fn is_wifi_on(&self) -> bool {
        self.wifi.is_some()
    }

    /// The value of the information characteristic.
    pub fn information(&self) -> String {
        let bytes = self.options.address.iter();
        let address: String = bytes.map(|byte| format!("{byte:02X}")).collect();
        format!("0,{address},{address},{address},EMULATOR,EMU-0001,{address}")
    }

    /// Whether it has an owner.
    pub fn is_registered(&self) -> bool {
        self.options.registered
    }

    /// The finished recordings.
    pub fn files(&self) -> &[Stored] {
        &self.files
    }

    /// Changes the finished recordings behind the application's back.
    pub fn files_mut(&mut self) -> &mut Vec<Stored> {
        &mut self.files
    }

    /// The file of the active recording.
    pub fn active_file(&self) -> Option<&str> {
        self.recording.as_ref().map(|take| take.name.as_str())
    }

    /// Everything that happened since the start or the last
    /// [`clear_log`](Self::clear_log).
    pub fn log(&self) -> impl Iterator<Item = &Entry> {
        self.log.iter()
    }

    /// Forgets what happened.
    pub fn clear_log(&mut self) {
        self.log.clear();
    }

    pub(crate) fn note(&mut self, entry: Entry) {
        if self.log.len() == MAX_LOG {
            self.log.pop_front();
        }
        self.log.push_back(entry);
    }

    /// Takes the next notification that is due.
    pub fn next_notification(&mut self) -> Option<Vec<u8>> {
        let now = self.now;
        let link = self.link.as_mut()?;
        let is_due = link.outbox.front().is_some_and(|(due, _)| *due <= now);
        if !is_due {
            return None;
        }
        let (_, data) = link.outbox.pop_front()?;
        if link.is_closing && link.outbox.is_empty() {
            self.disconnect();
        }
        Some(data)
    }

    /// Queues a notification, for what the model cannot do itself.
    pub fn notify(&mut self, data: &[u8]) {
        let pauses = &mut self.faults.pauses;
        let pause = pauses
            .iter()
            .position(|pause| data.starts_with(pause.message.as_bytes()))
            .map(|index| pauses.remove(index));
        let max = self.options.max_write;
        let Some(link) = &mut self.link else { return };
        // A pause holds back everything after it.
        let mut due = link.outbox.back().map_or(self.now, |(due, _)| *due);
        let (start, rest) = data.split_at(pause.as_ref().map_or(data.len(), |pause| pause.after));
        let chunks = start.chunks(max).map(<[u8]>::to_vec);
        link.outbox.extend(chunks.map(|chunk| (due, chunk)));
        if let Some(Pause {
            duration: Some(duration),
            ..
        }) = pause
        {
            due = due.max(self.now) + duration;
            let chunks = rest.chunks(max).map(<[u8]>::to_vec);
            link.outbox.extend(chunks.map(|chunk| (due, chunk)));
        }
    }

    fn say(&mut self, text: &str) {
        self.notify(text.as_bytes());
    }

    /// When to call [`advance`](Self::advance) next, if nothing else happens.
    pub fn next_deadline(&self) -> Option<Duration> {
        let outbox = self.link.as_ref().and_then(|link| link.outbox.front());
        let outbox = outbox.map(|(due, _)| *due);
        outbox.into_iter().chain(self.next_event()).min()
    }

    fn next_event(&self) -> Option<Duration> {
        let audio = self.recording.as_ref().and_then(|take| {
            let (since, before) = take.running?;
            let packets = take.bytes.len() / PACKET_BYTES - before + BURST;
            Some(since + Duration::from_millis(packets as u64 * PACKET_MS))
        });
        let events = [
            self.approval_deadline(),
            audio,
            self.pressed.map(|(_, due)| due),
            self.wifi_deadline(),
        ];
        events.into_iter().flatten().min()
    }

    fn approval_deadline(&self) -> Option<Duration> {
        let link = self.link.as_ref().filter(|link| !link.approved)?;
        Some(link.since + APPROVAL_LIMIT)
    }

    fn wifi_deadline(&self) -> Option<Duration> {
        let wifi = self.wifi.as_ref().filter(|wifi| wifi.clients == 0)?;
        Some(wifi.unused_since + self.options.unused_wifi_limit)
    }

    /// Does everything that is due until `now`.
    pub fn advance(&mut self, now: Duration) {
        while let Some(due) = self.next_event().filter(|due| *due <= now) {
            self.now = due.max(self.now);
            self.hear(BURST);
            if self.approval_deadline().is_some_and(|due| due <= self.now) {
                self.disconnect();
            }
            if let Some((action, _)) = self.pressed.take_if(|(_, due)| *due <= self.now)
                && self.can(action)
            {
                self.record(action);
            }
            if self.wifi_deadline().is_some_and(|due| due <= self.now) {
                self.stop_wifi();
            }
        }
        self.now = self.now.max(now);
    }

    /// Presses its button.
    pub fn press(&mut self, action: Action) {
        if !self.can(action) {
            return;
        }
        if self.link.as_ref().is_some_and(|link| link.approved) {
            self.pressed = Some((action, self.now + ECHO_LIMIT));
            self.say(&format!("*DEV#devrec#{}#0#0#", action as u8));
        } else {
            self.record(action);
        }
    }

    fn can(&self, action: Action) -> bool {
        let running = self.recording.as_ref().map(|take| take.running.is_some());
        match action {
            Action::Start => running.is_none() && self.options.registered && self.free() > 0,
            Action::Pause => running == Some(true),
            Action::Resume => running == Some(false),
            Action::Stop => running.is_some(),
        }
    }

    /// The time of day, as the application set it.
    fn seconds(&self) -> u64 {
        (EPOCH + self.now.as_secs()).saturating_add_signed(self.clock_offset)
    }

    fn record(&mut self, action: Action) {
        if matches!(action, Action::Pause | Action::Stop) {
            self.hear(1);
        }
        if action == Action::Start {
            let name = loop {
                self.serial += 1;
                let name = format!("REC{:05}.raw", self.serial);
                if self.files.iter().all(|file| file.name != name) {
                    break name;
                }
            };
            self.recording = Some(Take {
                name,
                serial: self.serial,
                start: self.seconds(),
                bytes: Vec::new(),
                running: None,
            });
        }
        // It can end by itself when the storage is full.
        let now = self.now;
        let Some(take) = &mut self.recording else {
            return;
        };
        take.running = matches!(action, Action::Start | Action::Resume)
            .then(|| (now, take.bytes.len() / PACKET_BYTES));
        let file = take.name.clone();
        if action == Action::Stop {
            self.keep();
        }
        self.note(Entry::Recording { action, file });
    }

    fn keep(&mut self) {
        if let Some(take) = self.recording.take().filter(|take| !take.bytes.is_empty()) {
            self.files.push(Stored {
                name: take.name,
                bytes: take.bytes.into(),
                start: take.start,
                end: self.seconds().max(take.start),
            });
        }
    }

    /// Records what the microphone heard, in pieces of at least `burst` packets.
    fn hear(&mut self, burst: usize) {
        loop {
            let free = self.free();
            let Some(take) = &mut self.recording else {
                return;
            };
            let Some((since, before)) = take.running else {
                return;
            };
            let due = before + ((self.now - since).as_millis() as u64 / PACKET_MS) as usize;
            let packets = take.bytes.len() / PACKET_BYTES;
            let missing = due.saturating_sub(packets).min(BURST);
            if missing == 0 || missing < burst {
                return;
            }
            if free < (missing * PACKET_BYTES) as u64 {
                let file = take.name.clone();
                self.keep();
                self.note(Entry::Recording {
                    action: Action::Stop,
                    file,
                });
                self.say("*DEV#devrec#0#0#0#");
                return;
            }
            let start = take.bytes.len();
            let microphone = &self.options.microphone;
            for offset in start..start + missing * PACKET_BYTES {
                take.bytes.push(microphone[offset % microphone.len()]);
            }
            let heard = take.bytes[start..].to_vec();
            if !self.faults.mute && self.link.as_ref().is_some_and(|link| link.approved) {
                let head = format!("*DEV#stream#{}#{PACKET_BYTES}#", heard.len());
                self.notify(&[head.as_bytes(), &heard].concat());
            }
        }
    }

    fn free(&self) -> u64 {
        let active = self.recording.as_ref().map_or(0, |take| take.bytes.len());
        let used = active
            + self
                .files
                .iter()
                .map(|file| file.bytes.len())
                .sum::<usize>();
        (self.options.capacity_kb * 1024).saturating_sub(used as u64)
    }

    fn capacity(&self) -> String {
        format!("{}#{}#", self.free() / 1024, self.options.capacity_kb)
    }

    /// Receives a value on the command characteristic. `open_wifi` has to
    /// create an access point when the recorder wants one.
    pub fn write(&mut self, data: &[u8], open_wifi: impl FnOnce() -> io::Result<AccessPoint>) {
        let Some(command) = data
            .strip_prefix(b"*APP#")
            .and_then(|data| data.strip_suffix(b"#"))
            .filter(|_| self.link.as_ref().is_some_and(|link| !link.is_closing))
            .filter(|_| data.len() <= self.options.max_write)
        else {
            return;
        };
        let name = command.split(|byte| *byte == b'#').next();
        let name = String::from_utf8_lossy(name.unwrap_or_default()).into_owned();
        let is_binary = matches!(name.as_str(), "appkey" | "algkey");
        let text = String::from_utf8_lossy(if is_binary { name.as_bytes() } else { command });
        self.note(Entry::Command(text.clone().into_owned()));

        let sent = self.link.as_ref().map_or(0, |link| link.outbox.len());
        if name == "appkey" {
            let accepted = self
                .options
                .keys
                .approve(&command[(name.len() + 1).min(command.len())..]);
            self.authenticate(accepted);
        } else if name != "switch" && self.link.as_ref().is_some_and(|link| link.approved) {
            let mut fields = text.split('#').skip(1);
            let fields = std::array::from_fn(|_| fields.next().unwrap_or_default());
            self.obey(&name, fields, open_wifi);
        }
        if self.faults.silent.contains(&name.as_str())
            && let Some(link) = &mut self.link
        {
            link.outbox.truncate(sent);
        }
        if self.faults.drops_link_at == Some(name.as_str()) {
            self.faults.drops_link_at = None;
            self.disconnect();
        }
    }

    fn authenticate(&mut self, accepted: bool) {
        self.note(Entry::Authenticated { accepted });
        if let Some(link) = &mut self.link {
            link.approved = accepted;
        }
        self.say(if accepted {
            "*DEV#appkey#0#"
        } else {
            "*DEV#appkey#1#"
        });
        if let Some(take) = self.recording.as_ref().filter(|_| accepted) {
            let action = if take.running.is_some() {
                Action::Start
            } else {
                Action::Pause
            };
            self.confirm(action, 0);
        }
    }

    /// Says what the recording does. `kind` 1 answers a command.
    fn confirm(&mut self, action: Action, kind: u8) {
        let take = self.recording.as_ref();
        let packets = take.map_or(0, |take| take.bytes.len() / PACKET_BYTES) as u64;
        let elapsed = if kind == 0 { packets * PACKET_MS } else { 0 };
        let mut message = format!("*DEV#record#{}#0#{FORMAT}#{kind}#{elapsed}#", action as u8);
        // It leaves the file out when there is none anymore.
        if let Some(take) = take {
            message.push_str(&format!("{}#{}#", take.serial, take.name));
        }
        self.say(&message);
    }

    fn obey(
        &mut self,
        name: &str,
        [first, second, third]: [&str; 3],
        open_wifi: impl FnOnce() -> io::Result<AccessPoint>,
    ) {
        match name {
            // The 16 bytes are arbitrary, and one of them is a delimiter.
            "algkey" => self.notify(
                b"*DEV#algkey#\xf0\x23\x94\x03\xbd\x92\xec\x59\x47\x80\x52\xb8\x19\xff\x00\x01#",
            ),
            "rtc" => {
                if let Ok(seconds) = first.parse::<i64>() {
                    self.clock_offset = seconds - (EPOCH + self.now.as_secs()) as i64;
                    self.say(&format!("*DEV#rtc#0#{seconds}#"));
                }
            }
            "ostype" => self.say("*DEV#ostype#"),
            "bound" => {
                self.options.registered = true;
                self.say("*DEV#bound#0#1#");
            }
            "unbound" => {
                self.options.registered = false;
                self.say("*DEV#unbound#0#0#");
            }
            "record" => {
                if let Some(action) = Action::parse(first) {
                    self.record_command(action);
                }
            }
            "mem" => {
                self.say("*DEV#mem#0#0#");
                self.say(&format!("*DEV#mem#{}", self.capacity()));
            }
            "getlist" => self.announce_listing(),
            "listreq" => self.send_listing(second.parse().unwrap_or(0)),
            "opusfile" => {
                if let (Ok(file), Ok(packet)) = (second.parse(), third.parse()) {
                    self.send_file(file, packet);
                }
            }
            // A physical recorder stops answering when this arrives over Bluetooth
            // while it sends a packet. Between packets it is harmless.
            "filecmd"
                if self
                    .link
                    .as_ref()
                    .is_some_and(|link| !link.outbox.is_empty()) =>
            {
                self.disconnect();
            }
            "delfile" => {
                let file = first.parse().ok().and_then(|number| self.file(number));
                let Some(file) = file.filter(|file| file.name == second) else {
                    return;
                };
                self.files.retain(|stored| *stored != file);
                self.say(&format!("*DEV#delfile#0#{first}#{second}#"));
            }
            "format" if self.recording.is_some() => self.say("*DEV#fmtret#1#"),
            "format" => {
                self.files.clear();
                self.say(&format!("*DEV#fmtret#0#{}", self.capacity()));
            }
            "default" if self.recording.is_none() => {
                self.files.clear();
                self.options.registered = false;
                self.say("*DEV#default#0#");
            }
            "wifi" if first == "1" => self.start_wifi(open_wifi),
            "wifi" if !self.faults.keeps_wifi_on => {
                self.stop_wifi();
                self.say("*DEV#wifi#0#");
            }
            _ => {}
        }
    }

    fn record_command(&mut self, action: Action) {
        if take(&mut self.faults.ignored_record_commands) {
            return;
        }
        self.pressed.take_if(|(pressed, _)| *pressed == action);
        let is_possible = self.can(action);
        if is_possible {
            self.record(action);
        }
        // It also confirms what it already did.
        if is_possible || self.recording.is_some() {
            self.confirm(action, 1);
        }
    }

    fn announce_listing(&mut self) {
        let entries: Vec<Value> = self
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| {
                let mut entry = json!({
                    "sn": self.first_number + index,
                    "name": file.name,
                    "size": file.bytes.len(),
                    "start_time": file.start,
                    "end_time": file.end,
                    // It says 80 for mono recordings too.
                    "frame_size": 80,
                });
                if self.options.lists_crc {
                    entry["crc"] = crc32fast::hash(&file.bytes).to_string().into();
                }
                entry
            })
            .collect();
        self.set_listing(Value::from(entries).to_string().into_bytes());
    }

    fn set_listing(&mut self, bytes: Vec<u8>) {
        let packets = bytes.len().div_ceil(self.options.bluetooth_packet);
        self.say("*DEV#getlist#0#");
        self.say(&format!("*DEV#flist#{}#{packets}#", bytes.len()));
        self.listing = Some(Listing {
            files: self.files.clone(),
            bytes,
        });
    }

    fn send_listing(&mut self, packet: usize) {
        let size = self.options.bluetooth_packet;
        let listing = self.listing.as_ref();
        let Some(body) = listing.and_then(|listing| packet_at(&listing.bytes, size, packet)) else {
            return;
        };
        let crc = crc32fast::hash(body);
        let head = format!("*DEV#listreq#{packet}#{}#{crc}#", body.len());
        let message = [head.as_bytes(), body].concat();
        self.notify(&message);
    }

    /// The recording with this number in the last listing.
    pub(crate) fn file(&self, number: usize) -> Option<Stored> {
        let index = number.checked_sub(self.first_number)?;
        self.listing.as_ref()?.files.get(index).cloned()
    }

    fn send_file(&mut self, number: usize, packet: usize) {
        let Some(file) = self.file(number).filter(|_| packet > 0) else {
            return;
        };
        if take(&mut self.faults.ignored_file_requests) {
            return;
        }
        let size = self.options.bluetooth_packet;
        if packet > 1 && take(&mut self.faults.duplicate_file_packets) {
            let message = self.file_packet("opusfile", &file, number, packet - 1, size);
            self.notify(&message.unwrap_or_default());
        }
        let (last, has_gap) = self.position;
        self.position = (packet, packet > 1 && (has_gap || packet > last + 1));
        let file = self.with_padding(file, size);
        if let Some(mut message) = self.file_packet("opusfile", &file, number, packet, size) {
            if take(&mut self.faults.damaged_file_packets) {
                damage(&mut message);
            }
            self.notify(&message);
        }
    }

    /// A physical recorder counts what it sent. When packets were left out, it
    /// fills the last one up to the full size.
    fn with_padding(&self, mut file: Stored, size: usize) -> Stored {
        if self.position.1 {
            let mut bytes = file.bytes.to_vec();
            bytes.resize(bytes.len().next_multiple_of(size), 0xAA);
            file.bytes = bytes.into();
        }
        file
    }

    pub(crate) fn file_packet(
        &mut self,
        kind: &str,
        file: &Stored,
        number: usize,
        packet: usize,
        size: usize,
    ) -> Option<Vec<u8>> {
        let mut body = packet_at(&file.bytes, size, packet)?.to_vec();
        if take(&mut self.faults.altered_packets) {
            damage(&mut body);
        }
        let total = file.bytes.len().div_ceil(size);
        let crc = crc32fast::hash(&body);
        let head = format!(
            "*DEV#{kind}#{number}#{total}#{packet}#{}#{crc}#",
            body.len()
        );
        Some([head.as_bytes(), &body].concat())
    }

    fn start_wifi(&mut self, open_wifi: impl FnOnce() -> io::Result<AccessPoint>) {
        if self.wifi.is_none() {
            let Ok(point) = open_wifi() else { return };
            self.wifi = Some(Wifi {
                point,
                clients: 0,
                unused_since: self.now,
            });
            self.note(Entry::Wifi { on: true });
        }
        if let Some(wifi) = &self.wifi {
            let port = wifi.point.port();
            self.say(&format!(
                "*DEV#wifi#1#127.0.0.1#{port}#127.0.0.1#{port}#{TEST_SSID}#{TEST_PASSWORD}#"
            ));
        }
        if self.options.wifi_drops_link {
            // The answer still arrives.
            if let Some(link) = &mut self.link {
                link.is_closing = true;
            }
        }
    }

    pub(crate) fn wifi_client(&mut self, arrived: bool) {
        let now = self.now;
        if let Some(wifi) = &mut self.wifi {
            if arrived {
                wifi.clients += 1;
            } else {
                wifi.clients = wifi.clients.saturating_sub(1);
            }
            wifi.unused_since = now;
        }
    }

    /// Turns the access point off.
    pub fn stop_wifi(&mut self) {
        if self.wifi.take().is_some() {
            self.note(Entry::Wifi { on: false });
            if self.faults.renumbers_after_wifi {
                self.first_number += 10;
                self.listing = None;
            }
        }
    }
}

/// Changes the last byte.
fn damage(message: &mut [u8]) {
    if let Some(byte) = message.last_mut() {
        *byte ^= 0xff;
    }
}

fn packet_at(bytes: &[u8], size: usize, packet: usize) -> Option<&[u8]> {
    bytes.chunks(size).nth(packet.checked_sub(1)?)
}
