//! Requests, replies, events, and file packets of protocol 20.
//!
//! All integers are little-endian. Offsets in this file count from the start
//! of the frame.

use recorders_core::Result;

use crate::invalid;

/// The only protocol version that this crate speaks.
pub const PROTOCOL: u16 = 20;
/// The GATT service, which a Note Pro also advertises.
pub const SERVICE: &str = "00001910-0000-1000-8000-00805f9b34fb";
/// The service in the advertisement, which is not the one of the connection.
pub const ADVERTISED_SERVICE: &str = "0000504c-0000-1000-8000-00805f9b34fb";
/// Notifications from the recorder. It cannot be read directly.
pub const NOTIFY: &str = "00002bb0-0000-1000-8000-00805f9b34fb";
/// Packets to the recorder, written with a response.
pub const WRITE: &str = "00002bb1-0000-1000-8000-00805f9b34fb";
/// The longest name in UTF-8 bytes.
pub const MAX_NAME: usize = 31;

const COMMAND_FRAME: u8 = 1;
const FILE_FRAME: u8 = 2;
const MAX_FRAME: usize = 255;
/// The file offset that marks the end of a transfer.
const END: u32 = u32::MAX;

/// Command 19 is an event with an unknown meaning. Some of them want an answer.
pub const EVENT: u16 = 19;
/// Follows a complete transfer.
pub const TRANSFER_DONE: u16 = 29;
/// The recorder asks whether the application is there. It disconnects when it
/// gets no answer.
pub const PRESENCE: u16 = 138;
/// The access point is off, on request or because nobody used it.
pub const WIFI_CLOSED: u16 = 141;
/// The status of [`OPEN_WIFI`] while an access point is on or still closing.
/// The recorder then keeps the earlier password.
pub const WIFI_IS_ON: u8 = 4;
/// Removes the Find My pairing. The recorder restarts instead of answering.
pub const RESET_FIND_MY: u16 = 128;

/// Setting 27.
pub const FIND_MY: u16 = 27;
/// Setting 32.
pub const BATTERY_MODE: u16 = 32;
/// Setting 49.
pub const BEACON: u16 = 49;

pub(crate) fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

pub(crate) fn u24_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], 0])
}

pub(crate) fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from(u16_at(bytes, at)) | u32::from(u16_at(bytes, at + 2)) << 16
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from(u32_at(bytes, at)) | u64::from(u32_at(bytes, at + 4)) << 32
}

/// A request and the reply that belongs to it.
pub struct Command<T> {
    /// The command number of the request.
    pub request: u16,
    /// The command number of the reply.
    pub reply: u16,
    /// Shorter replies are rejected, so that no missing byte reads as zero.
    min: usize,
    read: fn(&[u8]) -> T,
}

impl<T> Command<T> {
    const fn new(request: u16, reply: u16, min: usize, read: fn(&[u8]) -> T) -> Self {
        Self {
            request,
            reply,
            min,
            read,
        }
    }

    /// Reads a reply frame.
    pub fn parse(&self, frame: &[u8]) -> Result<T> {
        if command_of(frame) != Some(self.reply) || frame.len() < self.min {
            return Err(invalid(format!(
                "the reply to command {} has {} bytes, not at least {}",
                self.request,
                frame.len(),
                self.min
            )));
        }
        Ok((self.read)(frame))
    }
}

/// The reply to [`HELLO`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hello {
    /// Zero when the recorder accepts the account.
    pub status: u8,
    /// See [`PROTOCOL`].
    pub protocol: u16,
    /// The recorder's offset from UTC.
    pub utc_offset_minutes: i16,
    /// The firmware build, for example 67585.
    pub firmware: u32,
}

/// Names the account. The recorder does not answer another owner's account.
pub const HELLO: Command<Hello> = Command::new(1, 1, 16, |frame| Hello {
    status: frame[3],
    protocol: u16_at(frame, 4),
    utc_offset_minutes: i16::from(frame[6] as i8) * 60 + i16::from(frame[7] as i8),
    firmware: u24_at(frame, 13),
});

/// The reply to [`STATE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    /// The running or paused recording, or zero.
    pub active: u32,
    /// Whether the recorder stores a Find My token.
    pub has_find_my: bool,
}

/// Reads the state. It does not tell a paused recording from a running one.
pub const STATE: Command<State> = Command::new(3, 3, 16, |frame| State {
    active: u32_at(frame, 11),
    has_find_my: frame[15] == 1,
});

/// Sets the clock, from which recordings get their ids.
pub const SET_TIME: Command<u32> = Command::new(4, 4, 7, |frame| u32_at(frame, 3));

/// Reads the free and the total bytes.
pub const STORAGE: Command<(u64, u64)> =
    Command::new(6, 6, 19, |frame| (u64_at(frame, 3), u64_at(frame, 11)));

/// Reads or writes a setting. The reply has the setting and its value, which is
/// `u32::MAX` for an unknown setting.
pub const SETTING: Command<(u16, u32)> =
    Command::new(8, 8, 9, |frame| (u16_at(frame, 3), u32_at(frame, 5)));

/// Reads whether a charger is connected, and the percentage. Also an event.
pub const BATTERY: Command<(bool, u8)> = Command::new(9, 9, 5, |frame| (frame[3] == 1, frame[4]));

/// The replies to [`START`], [`PAUSE`], and [`RESUME`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Changed {
    /// The recording that the command was about.
    pub id: u32,
    /// Its size so far.
    pub bytes: u32,
    /// Zero on success.
    pub status: u8,
}

fn changed(frame: &[u8]) -> Changed {
    Changed {
        id: u32_at(frame, 3),
        bytes: u32_at(frame, 7),
        status: frame[11],
    }
}

/// Turns the access point on. The reply has a status: zero on success, or
/// [`WIFI_IS_ON`]. The same frame follows again when the network is up.
pub const OPEN_WIFI: Command<u8> = Command::new(10, 10, 4, |frame| frame[3]);
/// Turns the access point off. The reply has a status, zero on success.
/// [`WIFI_CLOSED`] follows after about 1.5 seconds.
pub const CLOSE_WIFI: Command<u8> = Command::new(13, 13, 4, |frame| frame[3]);
/// Like [`CLOSE_WIFI`], for a caller that waits until the access point is off.
pub const END_WIFI: Command<()> = Command::new(13, WIFI_CLOSED, 3, |_| ());

/// Starts a recording. Also an event.
pub const START: Command<Changed> = Command::new(20, 20, 12, changed);
/// Pauses a recording. Also an event.
pub const PAUSE: Command<Changed> = Command::new(21, 21, 12, changed);
/// Resumes a recording. Also an event.
pub const RESUME: Command<Changed> = Command::new(22, 22, 12, changed);

/// Stops the recording. The reply has its id and size. Also an event.
pub const STOP: Command<(u32, u32)> =
    Command::new(23, 23, 13, |frame| (u32_at(frame, 3), u32_at(frame, 9)));

/// One page of the recording list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// The number that the request had.
    pub request: u32,
    /// How many recordings all pages have together.
    pub total: u16,
    /// The position of the first entry.
    pub index: u16,
    /// The ids and sizes, oldest first.
    pub entries: Vec<(u32, u32)>,
}

/// Lists the recordings, in several replies. The recorder does not answer while
/// a recording is active or a computer uses its USB disk.
pub const LIST: Command<Page> = Command::new(26, 26, 11, |frame| Page {
    request: u32_at(frame, 3),
    total: u16_at(frame, 7),
    index: u16_at(frame, 9),
    // Each entry ends with two bytes whose meaning is unknown.
    entries: frame[11..]
        .as_chunks::<10>()
        .0
        .iter()
        .map(|entry| (u32_at(entry, 0), u32_at(entry, 4)))
        .collect(),
});

fn file_status(frame: &[u8]) -> (u32, u8) {
    (u32_at(frame, 3), frame[7])
}

/// Sends a recording. The reply has its id and a status, zero on success.
pub const FETCH: Command<(u32, u8)> = Command::new(28, 28, 8, file_status);
/// Stops sending.
pub const STOP_FETCH: Command<()> = Command::new(29, 30, 3, |_| ());
/// Deletes a recording. The reply is like that of [`FETCH`].
pub const DELETE: Command<(u32, u8)> = Command::new(30, 31, 8, file_status);
/// Turns the USB disk on or off, from the next cable connection on.
pub const USB_DISK: Command<bool> = Command::new(103, 103, 4, |frame| frame[3] == 0);

fn name(frame: &[u8]) -> String {
    let bytes = frame[3..].split(|&byte| byte == 0).next();
    let bytes = bytes.unwrap_or_default();
    // A name can end inside a character, because the field has a fixed size.
    let whole = match std::str::from_utf8(bytes) {
        Err(error) if error.error_len().is_none() => &bytes[..error.valid_up_to()],
        _ => bytes,
    };
    String::from_utf8_lossy(whole).into_owned()
}

/// Changes the name. The reply is that of [`NAME`].
pub const SET_NAME: Command<String> = Command::new(107, 108, 3, name);
/// Reads the name.
pub const NAME: Command<String> = Command::new(108, 108, 3, name);

/// The payload of [`HELLO`].
pub fn hello(account: &str) -> [u8; 35] {
    let mut payload = [b'0'; 35];
    payload[..3].copy_from_slice(&[2, 0, 0]);
    let units = account.encode_utf16().take(32);
    for (byte, character) in payload[3..].iter_mut().zip(char::decode_utf16(units)) {
        *byte = match character {
            Ok(character) if character.is_ascii() => character as u8,
            _ => b'?',
        };
    }
    payload
}

/// The payload of [`SET_TIME`].
pub fn set_time(unix_seconds: u32, utc_offset_minutes: i16) -> [u8; 6] {
    let [a, b, c, d] = unix_seconds.to_le_bytes();
    let hours = (utc_offset_minutes / 60) as u8;
    [a, b, c, d, hours, (utc_offset_minutes % 60) as u8]
}

/// The payload of [`SETTING`] that reads.
pub fn read_setting(setting: u16) -> [u8; 3] {
    let [low, high] = setting.to_le_bytes();
    [1, low, high]
}

/// The payload of [`SETTING`] that writes.
pub fn write_setting(setting: u16, value: u32) -> [u8; 7] {
    let [low, high] = setting.to_le_bytes();
    let [a, b, c, d] = value.to_le_bytes();
    [2, low, high, a, b, c, d]
}

/// The length of the access point's password. The recorder cuts a longer one.
pub const WIFI_PASSWORD: usize = 8;

/// The payload of [`OPEN_WIFI`]. The phone chooses the password.
pub fn open_wifi(password: &[u8; WIFI_PASSWORD]) -> [u8; WIFI_PASSWORD + 1] {
    let mut payload = [0; WIFI_PASSWORD + 1];
    payload[1..].copy_from_slice(password);
    payload
}

/// The payload of [`CLOSE_WIFI`].
pub const CLOSE: [u8; 1] = [0];

/// The payload of [`START`] and [`STOP`].
pub const START_OR_STOP: [u8; 2] = [1, 0];

/// The payload of [`PAUSE`] and [`RESUME`].
pub fn pause_or_resume(id: u32) -> [u8; 5] {
    let [a, b, c, d] = id.to_le_bytes();
    [a, b, c, d, 0]
}

/// The payload of [`LIST`].
pub fn list(request: u32) -> [u8; 9] {
    let mut payload = [0; 9];
    payload[..4].copy_from_slice(&request.to_le_bytes());
    payload
}

/// The payload of [`FETCH`]. An `end` of zero follows an active recording.
pub fn fetch(id: u32, start: u32, end: u32) -> [u8; 12] {
    let mut payload = [0; 12];
    payload[..4].copy_from_slice(&id.to_le_bytes());
    payload[4..8].copy_from_slice(&start.to_le_bytes());
    payload[8..].copy_from_slice(&end.to_le_bytes());
    payload
}

/// The payload of [`SET_NAME`], for a name of at most [`MAX_NAME`] bytes.
pub fn set_name(name: &str) -> [u8; MAX_NAME + 1] {
    let mut payload = [0; MAX_NAME + 1];
    payload[..name.len()].copy_from_slice(name.as_bytes());
    payload
}

/// Builds a command frame.
pub fn frame(command: u16, payload: &[u8]) -> Vec<u8> {
    debug_assert!(payload.len() <= MAX_FRAME - 3);
    let mut frame = Vec::with_capacity(3 + payload.len());
    frame.push(COMMAND_FRAME);
    frame.extend_from_slice(&command.to_le_bytes());
    frame.extend_from_slice(payload);
    frame
}

/// The command number of a command frame.
pub fn command_of(frame: &[u8]) -> Option<u16> {
    match frame {
        [COMMAND_FRAME, low, high, ..] => Some(u16::from_le_bytes([*low, *high])),
        _ => None,
    }
}

/// The answer that an event wants, if any.
pub fn answer(event: &[u8]) -> Option<Vec<u8>> {
    match command_of(event) {
        Some(PRESENCE) => Some(frame(PRESENCE, &[0xff, 8])),
        Some(EVENT) if event.get(7) == Some(&1) => Some(event[..7].to_vec()),
        _ => None,
    }
}

/// What the recorder sends during a transfer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilePacket {
    /// A part of the recording.
    Data {
        /// The recording.
        id: u32,
        /// The position of the first byte.
        offset: u32,
        /// At most 255 bytes.
        data: Vec<u8>,
    },
    /// The recorder reached the end of the range, or stopped before it.
    End {
        /// Whether it sent the whole range.
        complete: bool,
    },
    /// Follows a complete range.
    Done {
        /// The recording.
        id: u32,
    },
}

impl FilePacket {
    /// Reads a frame. Returns `None` for other and for truncated frames.
    pub fn read(frame: &[u8]) -> Option<Self> {
        if command_of(frame) == Some(TRANSFER_DONE) {
            return (frame.len() >= 7).then(|| Self::Done {
                id: u32_at(frame, 3),
            });
        }
        if frame.len() < 10 || frame[0] != FILE_FRAME {
            return None;
        }
        let data = frame.get(10..10 + usize::from(frame[9]))?;
        match (u32_at(frame, 5), data) {
            (END, [status]) => Some(Self::End {
                complete: *status == 1,
            }),
            (END, _) => None,
            (offset, _) => Some(Self::Data {
                id: u32_at(frame, 1),
                offset,
                data: data.to_vec(),
            }),
        }
    }

    /// Builds a frame.
    #[cfg(feature = "_testing")]
    pub fn encode(&self) -> Vec<u8> {
        let (id, offset, data) = match self {
            Self::Data { id, offset, data } => (*id, *offset, data.as_slice()),
            Self::End { complete: true } => (0, END, [1].as_slice()),
            Self::End { complete: false } => (0, END, [2].as_slice()),
            Self::Done { id } => {
                let [a, b, c, d] = id.to_le_bytes();
                return frame(TRANSFER_DONE, &[a, b, c, d, 0xff, 0xff]);
            }
        };
        assert!(data.len() <= 255, "a file packet has at most 255 bytes");
        let mut frame = vec![FILE_FRAME];
        frame.extend_from_slice(&id.to_le_bytes());
        frame.extend_from_slice(&offset.to_le_bytes());
        frame.push(data.len() as u8);
        frame.extend_from_slice(data);
        frame
    }
}
