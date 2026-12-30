use std::{
    io::{self, ErrorKind, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use crate::{
    Note,
    model::{Entry, Stored, take},
};

const MAX_COMMAND: usize = 96;

pub(crate) fn lock(note: &Mutex<Note>) -> MutexGuard<'_, Note> {
    note.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The TCP server of the recorder's access point, on the loopback interface.
/// It closes when it is dropped.
pub struct AccessPoint {
    port: u16,
    closed: Arc<AtomicBool>,
}

impl AccessPoint {
    /// Listens on a free port and serves the files of `note`.
    pub fn open(note: Weak<Mutex<Note>>) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let closed = Arc::<AtomicBool>::default();
        let is_closed = closed.clone();
        thread::spawn(move || {
            while let Ok((socket, _)) = listener.accept() {
                let Some(note) = note.upgrade().filter(|_| !is_closed.load(Ordering::SeqCst))
                else {
                    return;
                };
                let is_closed = is_closed.clone();
                thread::spawn(move || {
                    lock(&note).wifi_client(true);
                    // The peer hangs up to cancel.
                    let _ = serve(socket, &note, &is_closed);
                    lock(&note).wifi_client(false);
                });
            }
        });
        Ok(Self { port, closed })
    }

    /// The port that it listens on.
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for AccessPoint {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        // Wakes the thread that accepts.
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
    }
}

struct Transfer {
    file: Stored,
    number: usize,
    next: usize,
    sent: usize,
}

/// Cuts the next command from `input`.
fn command(input: &mut Vec<u8>) -> io::Result<Option<String>> {
    if input.len() > MAX_COMMAND || !input.starts_with(&b"*APP#"[..input.len().min(5)]) {
        return Err(ErrorKind::InvalidData.into());
    }
    let marks = if input.starts_with(b"*APP#filect#") {
        7
    } else {
        3
    };
    let mut ends = input.iter().enumerate().filter(|(_, byte)| **byte == b'#');
    let Some((end, _)) = ends.nth(marks - 1) else {
        return Ok(None);
    };
    let command: Vec<u8> = input.drain(..=end).collect();
    String::from_utf8(command)
        .map(Some)
        .map_err(|_| ErrorKind::InvalidData.into())
}

fn serve(mut socket: TcpStream, note: &Mutex<Note>, closed: &AtomicBool) -> io::Result<()> {
    socket.set_nodelay(true)?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    socket.write_all(b"*DEV#filecmd#1#")?;
    let mut transfer: Option<Transfer> = None;
    let mut input = Vec::new();
    let mut buffer = [0; 1024];
    while !closed.load(Ordering::SeqCst) {
        let wait = if transfer.is_some() { 1 } else { 20 };
        socket.set_read_timeout(Some(Duration::from_millis(wait)))?;
        match socket.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(length) => input.extend_from_slice(&buffer[..length]),
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(error) => return Err(error),
        }
        while let Some(command) = command(&mut input)? {
            let mut note = lock(note);
            note.note(Entry::WifiCommand(
                command["*APP#".len()..command.len() - 1].into(),
            ));
            let fields: Vec<_> = command.split('#').collect();
            match fields.as_slice() {
                ["*APP", "filecmd", "0", ""] => transfer = None,
                ["*APP", "wifi", "0", ""] if note.faults.keeps_wifi_on => {}
                ["*APP", "wifi", "0", ""] => {
                    note.stop_wifi();
                    return Ok(());
                }
                ["*APP", "filect", _, number, packet, _, _, ""] => {
                    let invalid = |_| io::Error::from(ErrorKind::InvalidData);
                    let number = number.parse().map_err(invalid)?;
                    let next = packet.parse::<usize>().map_err(invalid)?.max(1);
                    if !take(&mut note.faults.ignored_wifi_requests) {
                        transfer = note.file(number).map(|file| Transfer {
                            file,
                            number,
                            next,
                            sent: 0,
                        });
                    }
                }
                _ => return Err(ErrorKind::InvalidData.into()),
            }
        }
        let Some(running) = &mut transfer else {
            continue;
        };
        let message = {
            let mut note = lock(note);
            if note.faults.disconnect_wifi_after == Some(running.sent) {
                return Ok(());
            }
            if note.faults.stall_wifi_after == Some(running.sent) {
                continue;
            }
            let size = note.options.wifi_packet;
            let message =
                note.file_packet("filect", &running.file, running.number, running.next, size);
            message.map(|mut message| {
                if take(&mut note.faults.damaged_wifi_packets)
                    && let Some(byte) = message.last_mut()
                {
                    *byte ^= 0xff;
                }
                message
            })
        };
        match message {
            Some(message) => {
                socket.write_all(&message)?;
                running.next += 1;
                running.sent += 1;
            }
            None => transfer = None,
        }
    }
    Ok(())
}
