//! The recorder's Wi-Fi connection, as a TCP connection on this computer.

use std::{
    io::ErrorKind,
    net::{Ipv4Addr, TcpStream},
    thread,
    time::Duration,
};

use tungstenite::{Error, HandshakeError, Message, client::client};

use crate::air::Visit;

const DIAL_PAUSE: Duration = Duration::from_millis(100);
/// Also how long it takes to notice that the network is gone.
const TURN: Duration = Duration::from_millis(2);

/// The recorder dials the phone again and again until the network is gone.
pub(crate) fn dial(visit: &Visit, port: u16) {
    while let Some(may_dial) = visit.may_dial() {
        if may_dial && let Ok(stream) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)) {
            // Whatever ended it, the recorder dials again.
            let _ = talk(visit, stream, port);
        }
        thread::sleep(DIAL_PAUSE);
    }
}

/// Exchanges messages until the connection or the network is gone.
fn talk(visit: &Visit, stream: TcpStream, port: u16) -> Option<()> {
    stream.set_nodelay(true).ok()?;
    // Not with timeouts: on Windows, a socket is unusable after one.
    stream.set_nonblocking(true).ok()?;
    // With the path that the recorder asks for.
    let mut attempt = client(format!("ws://127.0.0.1:{port}//"), stream);
    let mut socket = loop {
        match attempt {
            Ok((socket, _)) => break socket,
            Err(HandshakeError::Interrupted(waiting)) => {
                visit.may_dial()?;
                thread::sleep(TURN);
                attempt = waiting.handshake();
            }
            Err(HandshakeError::Failure(_)) => return None,
        }
    };
    visit.with(|recorder, now| recorder.connect_wifi(now))?;
    loop {
        let is_sent = unless_waiting(socket.flush())?.is_some();
        // The phone reads too slowly otherwise.
        let messages = visit.with(|recorder, now| match is_sent {
            true => recorder.poll_wifi(now),
            false => Some(Vec::new()),
        })?;
        for message in messages? {
            unless_waiting(socket.write(Message::Binary(message.into())))?;
        }
        match unless_waiting(socket.read())? {
            Some(Message::Binary(message)) => {
                visit.with(|recorder, now| recorder.receive_wifi(now, &message))?;
            }
            Some(_) => {}
            None => thread::sleep(TURN),
        }
    }
}

/// Returns `None` when the connection is over, and `Some(None)` when the socket
/// is not ready.
fn unless_waiting<T>(result: Result<T, Error>) -> Option<Option<T>> {
    match result {
        Ok(value) => Some(Some(value)),
        Err(Error::Io(error)) if error.kind() == ErrorKind::WouldBlock => Some(None),
        Err(_) => None,
    }
}
