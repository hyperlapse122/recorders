//! The firmware of an imaginary recorder.
//!
//! It knows nothing about the `recorders` crates. A platform implementation
//! moves its GATT values and joins its access point. Its replies carry no
//! command number, so an unfinished exchange would corrupt the next one.

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();

use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

const CHUNK: usize = 128;
/// Bluetooth transfers start at a multiple of this.
const PACKET: usize = 1000;
const PASSWORD: &str = "hotspot-secret";
const SSID: &str = "TOY-AP";

struct Stored {
    id: String,
    data: Vec<u8>,
}

#[derive(Default)]
struct State {
    connected: bool,
    registered: bool,
    replies: VecDeque<Vec<u8>>,
    /// The recording and the offset of a running Bluetooth transfer.
    stream: Option<(Vec<u8>, usize)>,
    recordings: Vec<Stored>,
    phase: String,
    light: bool,
    access_point: bool,
    joined: bool,
    lose_delete_reply: bool,
    log: Vec<String>,
}

/// One simulated recorder.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct ToySimulator(Arc<Mutex<State>>);

impl ToySimulator {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.0)
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl ToySimulator {
    /// Creates a recorder with the recordings `r1` to `r3`, `bytes` long each.
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn new(registered: bool, bytes: u32) -> Arc<Self> {
        let recordings = (1..=3u32)
            .map(|number| Stored {
                id: format!("r{number}"),
                data: (0..bytes)
                    .map(|index| (index.wrapping_mul(31 + number) >> 3) as u8)
                    .collect(),
            })
            .collect();
        Arc::new(Self(Arc::new(Mutex::new(State {
            registered,
            recordings,
            phase: "IDLE".into(),
            ..State::default()
        }))))
    }

    /// The manufacturer data that it advertises.
    pub fn advertisement(&self) -> Vec<u8> {
        let mut data = vec![b'T', u8::from(self.state().registered)];
        data.extend_from_slice(b"SN0042");
        data
    }

    /// Accepts a link. Refuses while a station is on the access point.
    pub fn connect(&self) -> bool {
        let mut state = self.state();
        // It gives up on an access point that nobody joined.
        state.access_point &= state.joined;
        state.connected = !state.access_point;
        state.replies.clear();
        state.stream = None;
        state.connected
    }

    /// Closes the link.
    pub fn disconnect(&self) {
        self.state().connected = false;
    }

    /// Whether the link is open.
    pub fn is_connected(&self) -> bool {
        self.state().connected
    }

    /// Receives a value on the write characteristic.
    pub fn write(&self, data: Vec<u8>) {
        let command = String::from_utf8_lossy(&data).into_owned();
        let mut state = self.state();
        if state.connected {
            state.log.push(command.clone());
            self.handle(&mut state, &command);
        }
    }

    /// Takes the next notification, when there is one.
    pub fn next_notification(&self) -> Option<Vec<u8>> {
        let mut state = self.state();
        if !state.connected {
            return None;
        }
        if let Some(reply) = state.replies.pop_front() {
            if state.access_point && state.replies.is_empty() {
                // Its radio serves either Bluetooth or Wi-Fi.
                state.connected = false;
            }
            return Some(reply);
        }
        let (data, offset) = state.stream.as_mut()?;
        let chunk = &data[*offset..data.len().min(*offset + CHUNK)];
        let mut frame = b"DATA ".to_vec();
        frame.extend_from_slice(&(*offset as u32).to_le_bytes());
        frame.extend_from_slice(chunk);
        *offset += chunk.len();
        if *offset == data.len() {
            state.stream = None;
        }
        Some(frame)
    }

    /// The battery level characteristic.
    pub fn battery(&self) -> u8 {
        87
    }

    /// Joins its access point.
    pub fn join(&self, ssid: String, password: String) -> bool {
        let mut state = self.state();
        state.joined = state.access_point && ssid == SSID && password == PASSWORD;
        state.joined
    }

    /// Leaves its access point, which then turns off.
    pub fn leave(&self) {
        let mut state = self.state();
        state.joined = false;
        state.access_point = false;
    }

    /// Whether a station is on its access point.
    pub fn has_station(&self) -> bool {
        self.state().joined
    }

    /// Starts a recording as its button does, before it has a name.
    pub fn press_button(&self) {
        let mut state = self.state();
        state.phase = "RECORDING -".into();
        let event = format!("EVENT {}", state.phase);
        state.replies.push_back(event.into_bytes());
    }

    /// Deletes, but never answers, the next delete command.
    pub fn lose_delete_reply(&self) {
        self.state().lose_delete_reply = true;
    }

    /// Whether it still stores a recording.
    pub fn stores(&self, id: String) -> bool {
        self.state().recordings.iter().any(|stored| stored.id == id)
    }

    /// Whether its light is on.
    pub fn light(&self) -> bool {
        self.state().light
    }

    /// The commands that it received, over either radio.
    pub fn log(&self) -> Vec<String> {
        self.state().log.clone()
    }
}

impl ToySimulator {
    fn handle(&self, state: &mut State, command: &str) {
        let words: Vec<_> = command.split(' ').collect();
        let reply = match words.as_slice() {
            ["HELLO", "1234"] => "WELCOME".into(),
            ["HELLO", _] => "DENIED".into(),
            ["REGISTER"] => {
                state.registered = true;
                "REGISTERED".into()
            }
            ["STATUS"] => format!("PHASE {}", state.phase),
            ["PHASE", phase] => {
                state.phase = match *phase {
                    "IDLE" => "IDLE".into(),
                    phase => format!("{phase} r9"),
                };
                format!("PHASE {}", state.phase)
            }
            ["LIGHT", value] => {
                state.light = *value == "ON";
                format!("LIGHT {value}")
            }
            ["LIST"] => {
                for (index, stored) in state.recordings.iter().enumerate() {
                    let entry = format!(
                        "ENTRY {} {} {} 61040 {}",
                        stored.id,
                        stored.data.len(),
                        1_790_000_000_123_u64 - index as u64 * 3_600_000,
                        crc32fast::hash(&stored.data)
                    );
                    state.replies.push_back(entry.into_bytes());
                }
                "LISTED".into()
            }
            ["GET", id, offset] => {
                let Some(data) = find(state, id) else { return };
                let offset = offset.parse::<usize>().ok();
                state.stream = offset.map(|offset| (data, offset / PACKET * PACKET));
                return;
            }
            ["STOP"] => {
                state.stream = None;
                "STOPPED".into()
            }
            ["DELETE", id] => {
                state.recordings.retain(|stored| stored.id != *id);
                if std::mem::take(&mut state.lose_delete_reply) {
                    return;
                }
                format!("DELETED {id}")
            }
            ["WIFI"] => match self.start_access_point() {
                Ok(port) => {
                    state.access_point = true;
                    format!("ACCESS {SSID} {PASSWORD} {port}")
                }
                Err(_) => "ERROR".into(),
            },
            _ => "ERROR".into(),
        };
        state.replies.push_back(reply.into_bytes());
    }

    /// Serves one transfer over a real socket on the loopback interface.
    fn start_access_point(&self) -> std::io::Result<u16> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let state = self.0.clone();
        thread::spawn(move || {
            if let Ok((socket, _)) = listener.accept() {
                // The peer hangs up to cancel.
                let _ = serve(&state, socket);
            }
        });
        Ok(port)
    }
}

fn find(state: &State, id: &str) -> Option<Vec<u8>> {
    let stored = state.recordings.iter().find(|stored| stored.id == id)?;
    Some(stored.data.clone())
}

fn serve(state: &Mutex<State>, mut socket: TcpStream) -> std::io::Result<()> {
    let mut request = String::new();
    BufReader::new(socket.try_clone()?).read_line(&mut request)?;
    let data = {
        let mut state = lock(state);
        if !state.joined {
            return Ok(());
        }
        state.log.push(format!("TCP {}", request.trim_end()));
        let words: Vec<_> = request.split_whitespace().collect();
        let ["GET", id, offset] = words.as_slice() else {
            return Ok(());
        };
        let data = find(&state, id).unwrap_or_default();
        data[offset.parse().unwrap_or(0).min(data.len())..].to_vec()
    };
    for chunk in data.chunks(2048) {
        socket.write_all(chunk)?;
        thread::sleep(Duration::from_millis(2));
    }
    Ok(())
}
