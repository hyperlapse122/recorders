//! Plays the board on the socket of the radio model, so that the tests of the
//! central and the driver need neither Renode nor firmware.

use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::Duration,
};

use genspark_firmware::Central;
use genspark_simulator::{Action, Note, Options};

use super::{Hands, gatt::Gatt};

const ADVERTISEMENT: u8 = 1;
const SCAN_RESPONSE: u8 = 2;
const CONNECT_REQUEST: u8 = 3;
const DATA: u8 = 4;
const TIME: u8 = 5;
const OVER: u8 = 6;
const ATT: [u8; 2] = [4, 0];

/// A link-layer packet: its kind and payload.
pub(crate) type Packet = (u8, Vec<u8>);

/// Advertisement and scan response, with their address.
pub(crate) fn advertising(note: &Note) -> Option<[Vec<u8>; 2]> {
    let address = [0x01, 0, 0, 0, 0, 0xc2];
    let manufacturer = note.advertisement()?;
    let name = b"SecondBrain Note";
    let flags = [2, 1, 6];
    let first = [&address[..], &flags, &[name.len() as u8 + 1, 9], name].concat();
    let length = manufacturer.len() as u8 + 1;
    let second = [&address[..], &[length, 0xff], &manufacturer].concat();
    Some([first, second])
}

/// The link layer of the recorder: joins and splits what its ATT server says.
pub(crate) struct Peripheral {
    pub(crate) gatt: Gatt,
    message: Vec<u8>,
    /// Payload bytes of a packet. More than 27 need an agreement.
    octets: usize,
    /// What it sent after it was connected, and then after each packet that it got.
    log: Vec<Vec<Packet>>,
}

impl Peripheral {
    fn new(gatt: Gatt, octets: usize) -> Self {
        Self {
            gatt,
            message: Vec::new(),
            octets,
            log: Vec::new(),
        }
    }

    fn connect(&mut self, now: Duration) -> Vec<Packet> {
        self.gatt.connect(now);
        self.message.clear();
        self.log.push(Vec::new());
        let octets = self.octets as u8;
        if octets > 27 {
            // LL_LENGTH_REQ
            let packet = (3, vec![0x14, octets, 0, 0x48, 8, octets, 0, 0x48, 8]);
            self.log(vec![packet])
        } else {
            Vec::new()
        }
    }

    /// Answers one packet.
    fn handle(&mut self, kind: u8, payload: &[u8]) -> Vec<Packet> {
        self.log.push(Vec::new());
        if kind == 3 {
            return Vec::new();
        }
        self.message.extend(payload);
        let length = self.message.first_chunk();
        let length = length.map_or(0, |bytes| u16::from_le_bytes(*bytes));
        if self.message.len() < usize::from(length) + 4 {
            return Vec::new();
        }
        let message = std::mem::take(&mut self.message);
        assert_eq!(message[2..4], ATT);
        let answer = self.gatt.handle(&message[4..]);
        self.log(answer.map_or_else(Vec::new, |pdu| split(&pdu, self.octets)))
    }

    fn notifications(&mut self) -> Vec<Packet> {
        let due: Vec<_> = std::iter::from_fn(|| self.gatt.notification()).collect();
        let octets = self.octets;
        self.log(due.iter().flat_map(|pdu| split(pdu, octets)).collect())
    }

    fn log(&mut self, packets: Vec<Packet>) -> Vec<Packet> {
        if let Some(last) = self.log.last_mut() {
            last.extend(packets.iter().cloned());
        }
        packets
    }
}

fn split(pdu: &[u8], octets: usize) -> Vec<Packet> {
    let message = [&(pdu.len() as u16).to_le_bytes()[..], &ATT, pdu].concat();
    let parts = message.chunks(octets).enumerate();
    parts
        .map(|(index, part)| (if index == 0 { 2 } else { 1 }, part.to_vec()))
        .collect()
}

/// What the test and the thread of the board share.
struct Board {
    peripheral: Peripheral,
    is_halted: bool,
}

/// A simulated recorder behind the socket.
pub(crate) struct Peer {
    board: Arc<Mutex<Board>>,
    thread: Option<JoinHandle<()>>,
}

impl Peer {
    pub(crate) fn start(options: Options, octets: usize) -> (Self, Arc<Central>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let central = Central::new(listener.local_addr().unwrap().port()).unwrap();
        let socket = listener.accept().unwrap().0;
        socket.set_nodelay(true).unwrap();
        let board = Arc::new(Mutex::new(Board {
            peripheral: Peripheral::new(Gatt::new(Note::new(options)), octets),
            is_halted: false,
        }));
        let shared = board.clone();
        let thread = thread::spawn(move || {
            let error = run(&shared, socket).unwrap_err();
            assert_ne!(error.kind(), io::ErrorKind::InvalidData, "{error}");
        });
        let peer = Self {
            board,
            thread: Some(thread),
        };
        (peer, Arc::new(central))
    }

    /// What it sent on its connection. See `Peripheral`.
    pub(crate) fn sent(&self) -> Vec<Vec<Packet>> {
        self.board.lock().unwrap().peripheral.log.clone()
    }
}

impl Hands for Peer {
    fn press_button(&mut self) {
        let note = &mut self.board.lock().unwrap().peripheral.gatt.note;
        note.press(if note.active_file().is_some() {
            Action::Stop
        } else {
            Action::Start
        });
    }

    fn halt(&mut self, is_halted: bool) {
        self.board.lock().unwrap().is_halted = is_halted;
    }
}

impl Drop for Peer {
    /// Finds the mistakes of the board's thread.
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take()
            && !thread::panicking()
        {
            thread.join().unwrap();
        }
    }
}

fn run(board: &Mutex<Board>, mut socket: TcpStream) -> io::Result<()> {
    let mut is_linked = false;
    for tick in 1u64.. {
        let now = Duration::from_millis(10 * tick);
        {
            let mut board = board.lock().unwrap();
            if !board.is_halted {
                let note = &mut board.peripheral.gatt.note;
                note.advance(now);
                if is_linked && !note.is_connected() {
                    is_linked = false;
                    send(&mut socket, OVER, &[])?;
                }
                if !is_linked && let Some(packets) = advertising(note) {
                    for (kind, packet) in [ADVERTISEMENT, SCAN_RESPONSE].into_iter().zip(packets) {
                        let head = [0x40, packet.len() as u8];
                        send(&mut socket, kind, &[&head[..], &packet].concat())?;
                    }
                }
                send_all(&mut socket, board.peripheral.notifications())?;
            }
        }
        send(&mut socket, TIME, &(10_000 * tick).to_le_bytes())?;
        loop {
            let frame = receive(&mut socket)?;
            let mut board = board.lock().unwrap();
            match frame[0] {
                TIME => break,
                CONNECT_REQUEST => {
                    is_linked = true;
                    send_all(&mut socket, board.peripheral.connect(now))?;
                }
                OVER => {
                    is_linked = false;
                    board.peripheral.gatt.note.disconnect();
                }
                DATA if frame[1] == 3 && frame[3] == 0x02 => {
                    is_linked = false;
                    board.peripheral.gatt.note.disconnect();
                    send(&mut socket, OVER, &[])?;
                }
                DATA if is_linked && !board.is_halted => {
                    let answers = board.peripheral.handle(frame[1], &frame[3..]);
                    send_all(&mut socket, answers)?;
                }
                _ => (),
            }
        }
    }
    Ok(())
}

fn send_all(socket: &mut TcpStream, packets: Vec<Packet>) -> io::Result<()> {
    for (kind, payload) in packets {
        let packet = [&[kind, payload.len() as u8][..], &payload].concat();
        send(socket, DATA, &packet)?;
    }
    Ok(())
}

fn send(socket: &mut TcpStream, kind: u8, payload: &[u8]) -> io::Result<()> {
    let length = (payload.len() as u16 + 1).to_le_bytes();
    socket.write_all(&[&length[..], &[kind], payload].concat())
}

fn receive(socket: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut length = [0; 2];
    socket.read_exact(&mut length)?;
    let mut frame = vec![0; u16::from_le_bytes(length).into()];
    socket.read_exact(&mut frame)?;
    Ok(frame)
}
