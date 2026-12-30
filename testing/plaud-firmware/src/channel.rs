//! The channel to a running board, and the clock of the board. See
//! `note_pro/link.cs` for the other end and `rom/src/ble.rs` for the radio
//! frames that it carries.

use std::{
    collections::{BTreeMap, VecDeque},
    future::Future,
    io::{self, ErrorKind, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use async_io::Timer;
use event_listener::Event;
use futures_lite::future::or;
use recorders_core::Clock;
use recorders_plaud::testing::COMPANY;

use crate::Screen;

const LOG_LINES: usize = 1000;
/// How long the board may take to appear, or a stranger to send a token.
const TOKEN_LIMIT: Duration = Duration::from_secs(2);
/// The real time after which a board that reports no time counts as stopped.
const STALL: Duration = Duration::from_secs(30);
/// How often a sleeper looks for a stopped board.
const STALL_CHECK: Duration = Duration::from_secs(1);

const MANUFACTURER_DATA: u8 = 0xff;
const WRITE_CHARACTERISTIC: u16 = 0x2bb1;
const NOTIFY_CHARACTERISTIC: u16 = 0x2bb0;
const CLIENT_CONFIGURATION: u16 = 0x2902;

mod from_board {
    pub(super) const RADIO: u8 = 1;
    pub(super) const CONSOLE: u8 = 2;
    pub(super) const SCREEN: u8 = 3;
    pub(super) const VIBRATION: u8 = 4;
    pub(super) const RESTART: u8 = 9;
    pub(super) const CLOCK: u8 = 10;
}

pub(crate) mod to_board {
    pub(super) const RADIO: u8 = 1;
    pub(crate) const BUTTON: u8 = 5;
    pub(crate) const POWER: u8 = 6;
    pub(crate) const BATTERY: u8 = 7;
    pub(crate) const SOUND: u8 = 8;
}

mod from_radio {
    pub(super) const READY: u8 = 0x01;
    pub(super) const ATTRIBUTE: u8 = 0x02;
    pub(super) const ADVERTISING_DATA: u8 = 0x03;
    pub(super) const ADVERTISING: u8 = 0x05;
    pub(super) const CONNECTION: u8 = 0x06;
    pub(super) const VALUE: u8 = 0x07;
    pub(super) const WRITTEN: u8 = 0x08;
    pub(super) const PROVISIONED: u8 = 0x0a;
}

pub(crate) mod to_radio {
    pub(crate) const CONNECT: u8 = 0x81;
    pub(crate) const DISCONNECT: u8 = 0x82;
    pub(crate) const WRITE: u8 = 0x83;
    pub(crate) const MTU: u8 = 0x85;
    pub(crate) const PROVISION: u8 = 0x90;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Phone {
    #[default]
    Absent,
    /// The phone asked for a connection, and the board did not answer yet.
    Requested,
    Connected,
    /// The phone closed the connection, and the board did not confirm it yet.
    Leaving,
}

#[derive(Default)]
struct Advertising {
    active: bool,
    /// What follows the company identifier of Plaud.
    manufacturer_data: Option<Vec<u8>>,
}

/// Everything that the board reported.
#[derive(Default)]
pub(crate) struct Reported {
    /// The number of times that the application started its radio.
    pub(crate) starts: u32,
    pub(crate) phone: Phone,
    pub(crate) notifications: VecDeque<Vec<u8>>,
    /// The ATT status of the last write, 0 for success.
    pub(crate) written: Option<u16>,
    pub(crate) provisioned: Option<bool>,
    pub(crate) screen: Option<Screen>,
    pub(crate) vibrations: u64,
    /// The virtual time of the board.
    pub(crate) time: Duration,
    /// The virtual time of the last change of the picture.
    pub(crate) drawn: Duration,
    pub(crate) log: VecDeque<String>,
    pub(crate) ended: bool,
    attributes: BTreeMap<u16, u16>,
    advertising: BTreeMap<u8, Advertising>,
    line: Vec<u8>,
    radio: Vec<u8>,
}

impl Reported {
    /// The set that advertises as a recorder, with its manufacturer data.
    pub(crate) fn advertisement(&self) -> Option<(u8, &[u8])> {
        self.advertising.iter().find_map(|(set, state)| {
            let data = state.manufacturer_data.as_deref()?;
            state.active.then_some((*set, data))
        })
    }

    pub(crate) fn write_handle(&self) -> Option<u16> {
        self.handle(WRITE_CHARACTERISTIC)
    }

    pub(crate) fn configuration_handle(&self) -> Option<u16> {
        let notify = self.handle(NOTIFY_CHARACTERISTIC)?;
        let (handle, kind) = self.attributes.range(notify + 1..).next()?;
        (*kind == CLIENT_CONFIGURATION).then_some(*handle)
    }

    fn handle(&self, kind: u16) -> Option<u16> {
        self.attributes
            .iter()
            .find_map(|(handle, other)| (*other == kind).then_some(*handle))
    }

    fn note(&mut self, line: String) {
        // Trace records hold numbers whose text is not in the file. Messages start with a time.
        let is_record = line.starts_with("app ") && !line.starts_with("app [");
        if is_record || line == "\"" {
            return;
        }
        if self.log.len() == LOG_LINES {
            self.log.pop_front();
        }
        self.log.push_back(line);
    }

    fn accept(&mut self, kind: u8, body: &[u8]) {
        match kind {
            from_board::RADIO => {
                self.radio.extend_from_slice(body);
                while let [kind, low, high, rest @ ..] = self.radio.as_slice() {
                    let length = usize::from(u16::from_le_bytes([*low, *high]));
                    let Some(frame) = rest.get(..length).map(<[u8]>::to_vec) else {
                        break;
                    };
                    let kind = *kind;
                    self.radio.drain(..3 + length);
                    self.radio_frame(kind, &frame);
                }
            }
            from_board::CONSOLE => {
                for byte in body {
                    if *byte == b'\n' {
                        let line = std::mem::take(&mut self.line);
                        self.note(String::from_utf8_lossy(&line).trim_end().to_owned());
                    } else {
                        self.line.push(*byte);
                    }
                }
            }
            from_board::SCREEN => {
                self.drawn = self.time;
                self.screen = Screen::read(body).or(self.screen.take());
            }
            from_board::VIBRATION => {
                if let Ok(count) = body.try_into() {
                    self.vibrations = u64::from_le_bytes(count);
                }
            }
            from_board::CLOCK => {
                if let Ok(time) = body.try_into() {
                    self.time = Duration::from_millis(u64::from_le_bytes(time));
                }
            }
            from_board::RESTART => {
                self.radio.clear();
                self.line.clear();
            }
            _ => self.note(format!("host: unknown frame {kind:#04x} from the board")),
        }
    }

    fn radio_frame(&mut self, kind: u8, body: &[u8]) {
        match (kind, body) {
            (from_radio::READY, _) => {
                self.starts += 1;
                self.phone = Phone::Absent;
                self.notifications.clear();
                self.attributes.clear();
                self.advertising.clear();
            }
            (from_radio::ATTRIBUTE, [low, high, 2, first, second, ..]) => {
                self.attributes.insert(
                    u16::from_le_bytes([*low, *high]),
                    u16::from_le_bytes([*first, *second]),
                );
            }
            (from_radio::ADVERTISING_DATA, [set, data @ ..]) => {
                self.advertising.entry(*set).or_default().manufacturer_data =
                    manufacturer_data(data).map(<[u8]>::to_vec);
            }
            (from_radio::ADVERTISING, [set, active]) => {
                self.advertising.entry(*set).or_default().active = *active != 0;
            }
            (from_radio::CONNECTION, [state]) => {
                // The board reports another state when it refuses or ends the connection.
                const CONNECTED: u8 = 2;
                self.phone = match self.phone {
                    _ if *state != CONNECTED => Phone::Absent,
                    Phone::Requested => Phone::Connected,
                    phone => phone,
                };
            }
            (from_radio::VALUE, [low, high, value @ ..]) => {
                let handle = u16::from_le_bytes([*low, *high]);
                if self.handle(NOTIFY_CHARACTERISTIC) == Some(handle)
                    && self.phone == Phone::Connected
                {
                    self.notifications.push_back(value.to_vec());
                }
            }
            (from_radio::WRITTEN, [_, _, low, high]) => {
                self.written = Some(u16::from_le_bytes([*low, *high]));
            }
            (from_radio::PROVISIONED, [stored]) => self.provisioned = Some(*stored != 0),
            _ => {}
        }
    }
}

/// Finds the manufacturer data of Plaud in a list of advertising structures.
fn manufacturer_data(mut data: &[u8]) -> Option<&[u8]> {
    while let [length, rest @ ..] = data {
        let entry = rest.get(..usize::from(*length))?;
        match entry {
            [MANUFACTURER_DATA, low, high, value @ ..]
                if u16::from_le_bytes([*low, *high]) == COMPANY =>
            {
                return Some(value);
            }
            [] => return None,
            _ => data = &rest[entry.len()..],
        }
    }
    None
}

struct State {
    reported: Reported,
    /// The real time of the last report of the clock.
    heard: Instant,
    /// The real time that passed while the board stood still.
    stalled: Duration,
}

impl State {
    /// The part of the silence since the last report that counts as time.
    fn stalling(&self) -> Duration {
        let silence = self.heard.elapsed();
        if self.reported.ended {
            silence
        } else {
            silence.saturating_sub(STALL)
        }
    }

    /// Call it before the silence ends or before the board does.
    fn settle(&mut self) {
        self.stalled += self.stalling();
        self.heard = Instant::now();
    }
}

struct Shared {
    state: Mutex<State>,
    changed: Event,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> Duration {
        let state = self.state();
        state.reported.time + state.stalled + state.stalling()
    }
}

/// The virtual time of the board. When the board stops, real time goes on
/// after 30 seconds, so that every wait ends.
#[derive(Clone)]
pub(crate) struct BoardClock(Arc<Shared>);

impl Clock for BoardClock {
    fn now(&self) -> Duration {
        self.0.now()
    }

    fn sleep_until(&self, deadline: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let shared = self.0.clone();
        Box::pin(async move {
            loop {
                let changed = shared.changed.listen();
                if shared.now() >= deadline {
                    return;
                }
                or(changed, async {
                    Timer::after(STALL_CHECK).await;
                })
                .await;
            }
        })
    }
}

/// The end of this process.
pub(crate) struct Channel {
    stream: TcpStream,
    shared: Arc<Shared>,
}

impl Channel {
    /// Listens on this computer. `call` makes the board connect to a port and
    /// send a token, and returns after it did.
    pub(crate) fn open(call: impl FnOnce(u16, &str) -> Result<(), String>) -> Result<Self, String> {
        let failed = |error: io::Error| format!("Could not listen for the board. {error}");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(failed)?;
        let port = listener.local_addr().map_err(failed)?.port();
        let mut token = [0; 16];
        getrandom::fill(&mut token).map_err(|error| format!("No random numbers. {error}"))?;
        let token = format!("{:032x}", u128::from_le_bytes(token));
        call(port, &token)?;
        listener.set_nonblocking(true).map_err(failed)?;
        Self::accept(&listener, &token)
            .map_err(|error| format!("The board did not connect to this process. {error}"))
    }

    /// Takes the first connection that presents the token.
    fn accept(listener: &TcpListener, token: &str) -> io::Result<Self> {
        let deadline = Instant::now() + TOKEN_LIMIT;
        let stream = loop {
            // The system can offer a connection a moment after its other end is open.
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(error)
                    if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    thread::park_timeout(Duration::from_millis(5));
                    continue;
                }
                Err(error) => return Err(error),
            };
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(TOKEN_LIMIT))?;
            let mut received = vec![0; token.len()];
            if stream.read_exact(&mut received).is_ok() && received == token.as_bytes() {
                break stream;
            }
        };
        stream.set_read_timeout(None)?;
        stream.set_nodelay(true)?;
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                reported: Reported::default(),
                heard: Instant::now(),
                stalled: Duration::ZERO,
            }),
            changed: Event::new(),
        });
        let reader = stream.try_clone()?;
        let target = Arc::clone(&shared);
        thread::Builder::new()
            .name("plaud-board".into())
            .spawn(move || receive(reader, &target))?;
        Ok(Self { stream, shared })
    }

    pub(crate) fn clock(&self) -> BoardClock {
        BoardClock(self.shared.clone())
    }

    /// Reads or changes what the board reported.
    pub(crate) fn with<T>(&self, act: impl FnOnce(&mut Reported) -> T) -> T {
        let result = act(&mut self.shared.state().reported);
        self.shared.changed.notify(usize::MAX);
        result
    }

    /// Waits until `check` returns something. Returns `None` when the board ended.
    pub(crate) async fn wait<T>(
        &self,
        mut check: impl FnMut(&mut Reported) -> Option<T>,
    ) -> Option<T> {
        loop {
            let changed = self.shared.changed.listen();
            {
                let reported = &mut self.shared.state().reported;
                if let Some(value) = check(reported) {
                    return Some(value);
                }
                if reported.ended {
                    return None;
                }
            }
            changed.await;
        }
    }

    pub(crate) fn send(&self, kind: u8, body: &[u8]) -> Result<(), String> {
        let length = (body.len() as u32).to_le_bytes();
        let frame = [&[kind], &length[..], body].concat();
        (&self.stream)
            .write_all(&frame)
            .map_err(|error| format!("The board stopped. {error}"))
    }

    pub(crate) fn send_radio(&self, kind: u8, parts: &[&[u8]]) -> Result<(), String> {
        let body = parts.concat();
        let length = (body.len() as u16).to_le_bytes();
        self.send(to_board::RADIO, &[&[kind], &length[..], &body].concat())
    }
}

/// Reads one frame. Returns `None` at the end of the connection.
fn frame(stream: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let mut header = [0; 5];
    stream.read_exact(&mut header).ok()?;
    let [kind, length @ ..] = header;
    let mut body = vec![0; u32::from_le_bytes(length) as usize];
    stream.read_exact(&mut body).ok()?;
    Some((kind, body))
}

fn receive(mut stream: TcpStream, shared: &Shared) {
    while let Some((kind, body)) = frame(&mut stream) {
        let mut state = shared.state();
        if kind == from_board::CLOCK {
            state.settle();
        }
        state.reported.accept(kind, &body);
        drop(state);
        shared.changed.notify(usize::MAX);
    }
    let mut state = shared.state();
    state.settle();
    state.reported.ended = true;
    state.reported.phone = Phone::Absent;
    state.reported.advertising.clear();
    drop(state);
    shared.changed.notify(usize::MAX);
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_lite::future::block_on;

    fn radio(reported: &mut Reported, kind: u8, body: &[u8]) {
        let mut frame = vec![kind];
        frame.extend_from_slice(&(body.len() as u16).to_le_bytes());
        frame.extend_from_slice(body);
        // The board can split a frame at any byte.
        for byte in frame {
            reported.accept(from_board::RADIO, &[byte]);
        }
    }

    #[test]
    fn only_an_active_set_with_plaud_data_counts_as_an_advertisement() {
        let mut reported = Reported::default();
        let data = from_radio::ADVERTISING_DATA;
        radio(&mut reported, data, &[0, 3, 3, 0x50, 0x4c]);
        radio(&mut reported, data, &[1, 2, 1, 6, 4, 0xff, 0x5d, 0, 9]);
        radio(&mut reported, from_radio::ADVERTISING, &[0, 1]);
        assert_eq!(reported.advertisement(), None);
        radio(&mut reported, from_radio::ADVERTISING, &[1, 1]);
        assert_eq!(reported.advertisement(), Some((1, &[9][..])));
        radio(&mut reported, from_radio::ADVERTISING, &[1, 0]);
        assert_eq!(reported.advertisement(), None);
    }

    #[test]
    fn a_truncated_advertising_structure_is_ignored() {
        assert_eq!(manufacturer_data(&[9, 0xff, 0x5d, 0]), None);
        assert_eq!(manufacturer_data(&[0, 0xff]), None);
        assert_eq!(manufacturer_data(&[]), None);
    }

    #[test]
    fn values_reach_the_phone_only_from_the_notify_characteristic() {
        let mut reported = Reported::default();
        for (handle, kind) in [(0x13u8, 0x2bb1u16), (0x15, 0x2bb0), (0x16, 0x2902)] {
            let [low, high] = kind.to_le_bytes();
            let attribute = [handle, 0, 2, low, high];
            radio(&mut reported, from_radio::ATTRIBUTE, &attribute);
        }
        assert_eq!(reported.write_handle(), Some(0x13));
        assert_eq!(reported.configuration_handle(), Some(0x16));
        radio(&mut reported, from_radio::VALUE, &[0x15, 0, 1]);
        assert!(reported.notifications.is_empty(), "no phone is connected");
        reported.phone = Phone::Requested;
        radio(&mut reported, from_radio::CONNECTION, &[2]);
        radio(&mut reported, from_radio::VALUE, &[0x18, 0, 2]);
        radio(&mut reported, from_radio::VALUE, &[0x15, 0, 3, 4]);
        assert_eq!(reported.notifications, [vec![3, 4]]);
        radio(&mut reported, from_radio::CONNECTION, &[0]);
        assert_eq!(reported.phone, Phone::Absent);
    }

    #[test]
    fn a_reset_in_the_middle_of_a_frame_does_not_hide_the_next_start() {
        let mut reported = Reported::default();
        reported.accept(from_board::RADIO, &[from_radio::VALUE, 200, 0, 1, 2]);
        reported.accept(from_board::RESTART, &[]);
        radio(&mut reported, from_radio::READY, &[]);
        assert_eq!(reported.starts, 1);
    }

    /// A channel whose board is the returned socket.
    fn channel() -> (Channel, TcpStream) {
        let mut board = None;
        let channel = Channel::open(|port, token| {
            let connect = || TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            let mut stranger = connect();
            stranger.write_all(&[b'?'; 32]).unwrap();
            let stream = board.insert(connect());
            stream.write_all(token.as_bytes()).unwrap();
            Ok(())
        });
        (channel.unwrap(), board.unwrap())
    }

    fn tick(board: &mut TcpStream, milliseconds: u64) {
        board.write_all(&[from_board::CLOCK, 8, 0, 0, 0]).unwrap();
        board.write_all(&milliseconds.to_le_bytes()).unwrap();
    }

    #[test]
    fn a_wait_follows_the_clock_of_the_board() {
        let (channel, mut board) = channel();
        let clock = channel.clock();
        let mut sleep = clock.sleep_until(Duration::from_secs(60));
        tick(&mut board, 59_900);
        let reported = |time| {
            block_on(channel.wait(|reported| (reported.time.as_millis() == time).then_some(())))
        };
        assert_eq!(reported(59_900), Some(()));
        assert!(block_on(futures_lite::future::poll_once(&mut sleep)).is_none());
        tick(&mut board, 60_000);
        block_on(sleep);
        assert_eq!(clock.now(), Duration::from_secs(60));
    }

    #[test]
    fn waits_end_after_the_board_stopped() {
        let (channel, mut board) = channel();
        tick(&mut board, 100);
        drop(board);
        assert_eq!(block_on(channel.wait(|_| None::<()>)), None);
        let clock = channel.clock();
        let end = clock.now() + Duration::from_millis(50);
        block_on(clock.sleep_until(end));
        assert!(clock.now() >= end);
    }
}
