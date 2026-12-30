//! The socket to the radio model, the time of the board, and the state of the link.

use std::{
    collections::VecDeque,
    future::Future,
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, TcpStream},
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use event_listener::{Event, Listener};
use recorders_core::{Clock, PlatformError};

use crate::{
    advertiser::Advertiser,
    link_layer::{
        ATT, CONTINUATION, CONTROL, DEFAULT_OCTETS, START, TERMINATE, control, signal, whole,
    },
};

/// Kinds of a socket frame. `renode/radio.cs` has the other end.
pub(crate) const ADVERTISEMENT: u8 = 1;
pub(crate) const SCAN_RESPONSE: u8 = 2;
const CONNECT_REQUEST: u8 = 3;
const DATA: u8 = 4;
const TIME: u8 = 5;
const OVER: u8 = 6;

/// How far the board runs with one permission. `radio.cs` calls it `Tick`.
const TICK: Duration = Duration::from_millis(10);

/// What the thread that reads the socket shares with everyone who waits.
///
/// The board stops at every tick until it gets a permission. The thread gives
/// one at most every 10 ms, and not while a message waits for its reader. So
/// board time never runs faster than real time, and it stands still while this
/// process does: nobody here has less time for an answer than with a recorder.
#[derive(Clone)]
pub(crate) struct Air(Arc<Shared>);

struct Shared {
    state: Mutex<State>,
    changed: Event,
}

pub(crate) struct State {
    socket: TcpStream,
    /// Virtual time since the emulator started.
    now: Duration,
    closed: Option<Instant>,
    pub(crate) heard: Advertiser,
    link: Option<Connection>,
    links: u64,
}

struct Connection {
    id: u64,
    octets: usize,
    /// L2CAP fragments of an unfinished message.
    message: Vec<u8>,
    /// Messages that nobody has read yet.
    att: VecDeque<Vec<u8>>,
    /// This side said goodbye.
    is_closing: bool,
    is_over: bool,
}

fn disconnected<T>(_: T) -> PlatformError {
    PlatformError::Disconnected
}

impl Air {
    pub(crate) fn open(port: u16) -> io::Result<Self> {
        let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
        socket.set_nodelay(true)?;
        let air = Self(Arc::new(Shared {
            state: Mutex::new(State {
                socket: socket.try_clone()?,
                now: Duration::ZERO,
                closed: None,
                heard: Advertiser::default(),
                link: None,
                links: 0,
            }),
            changed: Event::new(),
        }));
        let reader = air.clone();
        thread::Builder::new()
            .name("genspark-firmware-radio".into())
            .spawn(move || {
                let _ = reader.serve(&mut socket);
                let mut state = reader.state();
                state.closed = Some(Instant::now());
                state.end_link();
                drop(state);
                reader.changed();
            })?;
        Ok(air)
    }

    /// Follows the emulator until the socket closes.
    fn serve(&self, socket: &mut TcpStream) -> io::Result<()> {
        let mut permitted: Option<Instant> = None;
        loop {
            let frame = frame_from(socket)?;
            let is_tick = self.state().hear(&frame)?;
            self.changed();
            if is_tick {
                if let Some(permitted) = permitted {
                    thread::sleep(TICK.saturating_sub(permitted.elapsed()));
                }
                self.wait_for_readers();
                permitted = Some(Instant::now());
                self.state().send(TIME, &[])?;
            }
        }
    }

    fn wait_for_readers(&self) {
        loop {
            let changed = self.0.changed.listen();
            if !self.state().has_unread() {
                return;
            }
            changed.wait();
        }
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn changed(&self) {
        self.0.changed.notify(usize::MAX);
    }

    /// Waits until `ready` has a value. It is asked again at every tick.
    pub(crate) async fn until<T>(&self, mut ready: impl FnMut(&mut State) -> Option<T>) -> T {
        loop {
            let changed = self.0.changed.listen();
            let value = ready(&mut self.state());
            if let Some(value) = value {
                return value;
            }
            changed.await;
        }
    }

    /// Asks the advertiser that was heard last for a connection.
    pub(crate) fn connect(&self) -> Result<Link, PlatformError> {
        let mut state = self.state();
        let request = state
            .heard
            .connect_request()
            .ok_or(())
            .map_err(disconnected)?;
        state
            .send(CONNECT_REQUEST, &request)
            .map_err(disconnected)?;
        state.links += 1;
        let id = state.links;
        state.link = Some(Connection {
            id,
            octets: DEFAULT_OCTETS,
            message: Vec::new(),
            att: VecDeque::new(),
            is_closing: false,
            is_over: false,
        });
        Ok(Link {
            air: self.clone(),
            id,
        })
    }

    /// Breaks the connection without a goodbye.
    pub(crate) fn cut(&self) {
        let mut state = self.state();
        state.end_link();
        // Without an emulator there is nothing to cut.
        let _ = state.send(OVER, &[]);
        drop(state);
        self.changed();
    }

    /// Disconnects from the emulator, which then runs freely.
    pub(crate) fn close(&self) {
        let _ = self.state().socket.shutdown(Shutdown::Both);
    }
}

impl Clock for Air {
    fn now(&self) -> Duration {
        let state = self.state();
        // Without an emulator the system's clock goes on, so that no wait lasts forever.
        state.now + state.closed.map_or(Duration::ZERO, |at| at.elapsed())
    }

    fn sleep_until(&self, deadline: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let air = self.clone();
        Box::pin(async move {
            air.until(|state| (state.now >= deadline || state.is_closed()).then_some(()))
                .await;
            let left = deadline.saturating_sub(air.now());
            if !left.is_zero() {
                async_io::Timer::after(left).await;
            }
        })
    }
}

impl State {
    pub(crate) fn now(&self) -> Duration {
        self.now
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.is_some()
    }

    pub(crate) fn has_link(&self) -> bool {
        self.link.as_ref().is_some_and(|link| !link.is_over)
    }

    fn has_unread(&self) -> bool {
        let link = self.link.as_ref();
        link.is_some_and(|link| !link.is_closing && !link.att.is_empty())
    }

    fn end_link(&mut self) {
        if let Some(link) = &mut self.link {
            link.is_over = true;
        }
    }

    fn send(&mut self, kind: u8, payload: &[u8]) -> io::Result<()> {
        self.socket.write_all(&frame(kind, payload))
    }

    /// Handles a frame. True when the emulator waits for a permission to go on.
    fn hear(&mut self, frame: &[u8]) -> io::Result<bool> {
        match frame {
            [ADVERTISEMENT | SCAN_RESPONSE, ..] => self.heard.see(frame),
            [DATA, head, _, payload @ ..] => self.data(head & 3, payload)?,
            [OVER] => self.end_link(),
            [TIME, time @ ..] => {
                let time = time
                    .first_chunk()
                    .map_or(0, |time| u64::from_le_bytes(*time));
                self.now = Duration::from_micros(time);
                return Ok(true);
            }
            _ => (),
        }
        Ok(false)
    }

    /// Handles a data packet from the firmware.
    fn data(&mut self, kind: u8, payload: &[u8]) -> io::Result<()> {
        let Some(link) = self.link.as_mut().filter(|link| !link.is_over) else {
            return Ok(());
        };
        if kind == CONTROL {
            if payload.first() == Some(&TERMINATE) {
                link.is_over = true;
            } else if let Some(reply) = control(payload, &mut link.octets) {
                self.send_data(CONTROL, &reply)?;
            }
            return Ok(());
        }
        if kind == START {
            link.message.clear();
        }
        link.message.extend_from_slice(payload);
        let Some((channel, payload)) = whole(&link.message) else {
            return Ok(());
        };
        let payload = payload.to_vec();
        link.message.clear();
        if channel == ATT {
            link.att.push_back(payload);
        } else if let Some(reply) = signal(channel, &payload) {
            self.send_message(channel, &reply)?;
        }
        Ok(())
    }

    fn send_message(&mut self, channel: u16, payload: &[u8]) -> io::Result<()> {
        let octets = self
            .link
            .as_ref()
            .map_or(DEFAULT_OCTETS, |link| link.octets);
        let mut message = (payload.len() as u16).to_le_bytes().to_vec();
        message.extend(channel.to_le_bytes());
        message.extend(payload);
        for (index, part) in message.chunks(octets).enumerate() {
            self.send_data(if index == 0 { START } else { CONTINUATION }, part)?;
        }
        Ok(())
    }

    fn send_data(&mut self, kind: u8, payload: &[u8]) -> io::Result<()> {
        let mut packet = vec![kind, payload.len() as u8];
        packet.extend(payload);
        self.send(DATA, &packet)
    }
}

/// The ATT channel of one connection. Dropping it says goodbye.
pub(crate) struct Link {
    air: Air,
    id: u64,
}

impl Link {
    pub(crate) fn send(&self, pdu: &[u8]) -> Result<(), PlatformError> {
        let mut state = self.air.state();
        self.open(&mut state)?;
        state.send_message(ATT, pdu).map_err(disconnected)
    }

    pub(crate) async fn receive(&self) -> Result<Vec<u8>, PlatformError> {
        let received = self
            .air
            .until(|state| {
                let link = state.link.as_mut().filter(|link| link.id == self.id);
                match link.and_then(|link| link.att.pop_front()) {
                    Some(pdu) => Some(Ok(pdu)),
                    None => self.open(state).err().map(Err),
                }
            })
            .await;
        // The board may have to go on.
        self.air.changed();
        received
    }

    fn open(&self, state: &mut State) -> Result<(), PlatformError> {
        let link = state.link.as_ref();
        if link.is_some_and(|link| link.id == self.id && !link.is_over) {
            Ok(())
        } else {
            Err(PlatformError::Disconnected)
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let mut state = self.air.state();
        if let Some(link) = state.link.as_mut().filter(|link| link.id == self.id) {
            link.is_closing = true;
            if !link.is_over {
                let _ = state.send_data(CONTROL, &[TERMINATE, 0x13]);
            }
        }
        drop(state);
        self.air.changed();
    }
}

fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = (payload.len() as u16 + 1).to_le_bytes().to_vec();
    frame.push(kind);
    frame.extend(payload);
    frame
}

fn frame_from(socket: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut length = [0; 2];
    socket.read_exact(&mut length)?;
    let mut frame = vec![0; u16::from_le_bytes(length).into()];
    socket.read_exact(&mut frame)?;
    Ok(frame)
}

#[cfg(test)]
mod tests;
