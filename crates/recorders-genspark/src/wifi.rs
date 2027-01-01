//! Downloads over the recorder's own access point.
//!
//! The recorder drops Bluetooth while the access point is on. It turns the
//! access point off when it is told to over TCP or Bluetooth, or about 90
//! seconds after nobody used it, and only then accepts Bluetooth again.

use std::{
    future::Future,
    io,
    net::{Ipv4Addr, SocketAddr, TcpStream},
    pin::pin,
    sync::Arc,
    time::Duration,
};

use async_io::Async;
use futures_lite::{AsyncReadExt, AsyncWriteExt, future::or};
use recorders_core::{
    Hotspot, HotspotAccess, Operation, Partial, RecorderError, Recording, Result,
};

use crate::{
    protocol::{MAX_PAYLOAD, Packet, decimal, invalid, numbers},
    session::GensparkSession,
    storage::{Layout, QUIET_LIMIT, TRIES, file_request},
    take::Stage,
};

/// The fewest remaining bytes for which Wi-Fi is worth its interruption.
///
/// Measured: Bluetooth carried 9,400 bytes a second. The slowest join took 30
/// seconds with its small transfer, and the slowest large transfer ran at
/// 15,200 bytes a second. Wi-Fi therefore wins when `n / 9400 > 30 + n / 15200`,
/// which is from about 740 KB, or six minutes of audio at 16 kbit/s.
pub(crate) const WORTHWHILE_BYTES: u64 = 750_000;

const ON: &str = "*APP#wifi#1#";
const OFF: &str = "*APP#wifi#0#";
const CANCEL: &str = "*APP#filecmd#0#";
const GREETING: &[u8] = b"*DEV#filecmd#1#";
const PACKET: &[u8] = b"*DEV#filect#";
const MAX_HEADER: usize = 96;

const ACCESS_LIMIT: Duration = Duration::from_secs(5);
/// Platforms wait up to a minute for the person and the network, and the
/// access point needs three seconds to appear.
const JOIN_LIMIT: Duration = Duration::from_secs(70);
const CONNECT_LIMIT: Duration = Duration::from_secs(15);
const REPEAT_AFTER: Duration = Duration::from_secs(1);
/// How long an access point that nobody uses stays on.
const UNUSED_LIMIT: Duration = Duration::from_secs(90);

fn network(error: io::Error) -> RecorderError {
    RecorderError::Platform {
        reason: format!("the Wi-Fi connection to the recorder failed: {error}"),
    }
}

struct Access {
    address: SocketAddr,
    ssid: String,
    password: String,
}

impl Access {
    fn parse(answer: &[u8]) -> Result<Self> {
        Self::fields(answer).ok_or_else(|| invalid("the Wi-Fi access data is malformed"))
    }

    fn fields(answer: &[u8]) -> Option<Self> {
        let fields: Vec<_> = std::str::from_utf8(answer).ok()?.split('#').collect();
        let ["*DEV", "wifi", "1", host, port, _, _, ssid, password, ""] = fields.as_slice() else {
            return None;
        };
        let host: Ipv4Addr = host.parse().ok()?;
        let port = u16::try_from(decimal(port.as_bytes())?).ok()?;
        let is_usable = port != 0
            && !host.is_unspecified()
            && !host.is_multicast()
            && !host.is_broadcast()
            // Only the emulator is on this computer.
            && (!host.is_loopback() || *ssid == "Note-Emulator")
            && (1..=32).contains(&ssid.len())
            && !ssid.chars().any(char::is_control)
            && (8..=63).contains(&password.len())
            && password.bytes().all(|byte| (b' '..=b'~').contains(&byte));
        is_usable.then(|| Self {
            address: (host, port).into(),
            ssid: (*ssid).to_owned(),
            password: (*password).to_owned(),
        })
    }
}

/// How far a transfer got, for the code that ends it.
#[derive(Default)]
struct Visit {
    /// Where the access point listens, once this computer has joined it.
    joined: Option<SocketAddr>,
    socket: Option<Async<TcpStream>>,
    /// The local file did not take the bytes. Bluetooth would not change that.
    is_rejected: bool,
}

impl GensparkSession {
    /// Transfers what is missing and gets the Bluetooth link back.
    ///
    /// Succeeds with an incomplete file when Bluetooth should do the rest. The
    /// recordings can then have other numbers.
    pub(crate) async fn fetch_over_wifi(
        &mut self,
        number: u64,
        recording: &Recording,
        partial: &mut Partial,
        operation: &Operation,
        hotspot: Arc<dyn Hotspot>,
    ) -> Result<()> {
        operation.check()?;
        let mut visit = Visit::default();
        let result = self
            .transfer(number, recording, partial, operation, &mut visit, hotspot)
            .await;
        if matches!(result, Err(RecorderError::Platform { .. })) {
            // A broken socket cannot carry the end. A new one may.
            visit.socket = None;
        }
        let is_off = self
            .switch_off(&mut visit, result.is_err(), operation)
            .await;
        self.context.leave().await;

        if result == Err(RecorderError::Busy) && self.has_link() {
            return result;
        }
        let patience = if is_off || partial.is_complete() {
            Duration::ZERO
        } else {
            UNUSED_LIMIT
        };
        let recovered = self.recover(operation, patience).await;
        if partial.is_complete() {
            // The next call finds out when the link is still down.
            return Ok(());
        }
        if visit.is_rejected
            || matches!(result, Err(RecorderError::Busy | RecorderError::Cancelled))
        {
            return result;
        }
        operation.check()?;
        recovered.map_err(|error| match error {
            // Without a link, the connection is over.
            RecorderError::Platform { reason } => RecorderError::Disconnected { reason },
            error => error,
        })?;
        if self.take.stage != Stage::Idle {
            return Err(RecorderError::Busy);
        }
        self.send(OFF).await
    }

    async fn transfer(
        &mut self,
        number: u64,
        recording: &Recording,
        partial: &mut Partial,
        operation: &Operation,
        visit: &mut Visit,
        hotspot: Arc<dyn Hotspot>,
    ) -> Result<()> {
        self.send(ON).await?;
        let parse = |answer: &[u8]| {
            answer
                .starts_with(b"*DEV#wifi#1#")
                .then(|| Access::parse(answer))
        };
        let access = self
            .answer(operation, ACCESS_LIMIT, parse)
            .await?
            .ok_or(RecorderError::NoReply)??;

        let context = self.context.clone();
        let network = HotspotAccess::new(access.ssid, access.password);
        let join = context.join_with(operation, hotspot, network, JOIN_LIMIT);
        self.beside_bluetooth(operation, JOIN_LIMIT, join)
            .await?
            .ok_or(RecorderError::NoReply)?;
        visit.joined = Some(access.address);

        let socket = self.connect(access.address, operation).await?;
        let socket = visit.socket.insert(socket);
        self.receive(
            socket,
            number,
            recording,
            partial,
            operation,
            &mut visit.is_rejected,
        )
        .await
    }

    /// Awaits `future` for at most `limit`, and follows the recorder over
    /// Bluetooth meanwhile, as long as that link is up. A recording that starts
    /// ends the transfer.
    async fn beside_bluetooth<T>(
        &mut self,
        operation: &Operation,
        limit: Duration,
        future: impl Future<Output = Result<T>>,
    ) -> Result<Option<T>> {
        enum Turn<T, M> {
            Wifi(T),
            Bluetooth(M),
        }
        let deadline = self.context.now() + limit;
        let mut future = pin!(future);
        loop {
            operation.check()?;
            let has_link = self.has_link();
            // Bluetooth first: the socket can be ready all the time.
            let bluetooth = async {
                Turn::Bluetooth(if has_link {
                    self.message(operation, deadline).await
                } else {
                    let left = deadline.saturating_sub(self.context.now());
                    self.context.sleep(operation, left).await.map(|()| None)
                })
            };
            match or(bluetooth, async { Turn::Wifi((&mut future).await) }).await {
                Turn::Wifi(result) => return result.map(Some),
                Turn::Bluetooth(Ok(None)) => return Ok(None),
                Turn::Bluetooth(Ok(Some(message))) => {
                    if self.handle(message).await.is_err() {
                        self.lose_link();
                    }
                    if self.take.stage != Stage::Idle {
                        return Err(RecorderError::Busy);
                    }
                }
                Turn::Bluetooth(Err(RecorderError::InvalidData { .. })) => {}
                Turn::Bluetooth(Err(error)) => {
                    operation.check()?;
                    if !has_link {
                        return Err(error);
                    }
                    self.lose_link();
                }
            }
        }
    }

    /// The network can be up a moment before the recorder is reachable.
    async fn connect(
        &mut self,
        address: SocketAddr,
        operation: &Operation,
    ) -> Result<Async<TcpStream>> {
        let deadline = self.context.now() + CONNECT_LIMIT;
        loop {
            let attempt = async { Ok(Async::<TcpStream>::connect(address).await) };
            let attempt = self
                .beside_bluetooth(operation, Duration::from_secs(1), attempt)
                .await?;
            let error = match attempt {
                Some(Ok(socket)) => return Ok(socket),
                Some(Err(error)) => error,
                None => io::ErrorKind::TimedOut.into(),
            };
            if self.context.now() >= deadline {
                return Err(network(error));
            }
            self.context
                .sleep(operation, Duration::from_millis(100))
                .await?;
        }
    }

    async fn receive(
        &mut self,
        socket: &mut Async<TcpStream>,
        file: u64,
        recording: &Recording,
        partial: &mut Partial,
        operation: &Operation,
        is_rejected: &mut bool,
    ) -> Result<()> {
        let mut input = Vec::new();
        let mut buffer = vec![0; 16 * 1024];
        let mut layout: Option<Layout> = None;
        let mut wanted = 1;
        let mut damaged = 0;
        // The time of a request that has no answer yet.
        let mut request: Option<Duration> = None;
        let mut is_ready = false;
        let mut progress = self.context.now();
        loop {
            let now = self.context.now();
            let quiet_at = progress + QUIET_LIMIT;
            let repeat_at = request
                .filter(|_| input.is_empty())
                .map(|sent| sent + REPEAT_AFTER);
            let until = repeat_at.unwrap_or(quiet_at).min(quiet_at);
            let read = async { socket.read(&mut buffer).await.map_err(network) };
            let read = self
                .beside_bluetooth(operation, until.saturating_sub(now), read)
                .await?;
            let mut status = None;
            match read {
                Some(0) => return Err(network(io::ErrorKind::UnexpectedEof.into())),
                Some(length) => input.extend_from_slice(&buffer[..length]),
                None if self.context.now() >= quiet_at => return Err(RecorderError::NoReply),
                None => status = Some(0),
            }

            let mut used = 0;
            while let Some((length, frame)) = Frame::parse(&input[used..])? {
                used += length;
                match frame {
                    Frame::Ready if !is_ready => {
                        is_ready = true;
                        status = Some(0);
                        progress = self.context.now();
                    }
                    Frame::Packet(number, packet)
                        if is_ready && number == file && packet.number == wanted =>
                    {
                        if !packet.is_intact {
                            damaged += 1;
                            if damaged == TRIES {
                                return Err(invalid("a packet arrived damaged every time"));
                            }
                            // What follows it is asked for again.
                            status = Some(1);
                            continue;
                        }
                        let layout =
                            layout.get_or_insert_with(|| Layout::new(&packet, partial.total()));
                        let (position, data) = layout.place(&packet)?;
                        if let Err(error) = partial.write(position, data) {
                            *is_rejected = true;
                            return Err(error);
                        }
                        if packet.number == layout.packets() {
                            return Ok(());
                        }
                        wanted += 1;
                        // The first packet only shows the width when a download resumes.
                        let next = layout.packet_at(partial.offset());
                        status = None;
                        if recording.crc32.is_some() && next > wanted {
                            wanted = next;
                            status = Some(0);
                        }
                        request = None;
                        damaged = 0;
                        progress = self.context.now();
                    }
                    _ => {}
                }
            }
            input.drain(..used);
            if let Some(status) = status {
                let command = file_request("filect", status, file, wanted);
                let write = async { socket.write_all(command.as_bytes()).await.map_err(network) };
                self.beside_bluetooth(operation, QUIET_LIMIT, write)
                    .await?
                    .ok_or(RecorderError::NoReply)?;
                request = Some(self.context.now());
            }
        }
    }

    /// Turns the access point off. Returns whether the recorder shows that it did.
    async fn switch_off(
        &mut self,
        visit: &mut Visit,
        is_early: bool,
        operation: &Operation,
    ) -> bool {
        let ending = operation.wind_down();
        let context = self.context.clone();
        if let (None, Some(address)) = (&visit.socket, visit.joined) {
            let connect = async { Async::<TcpStream>::connect(address).await.map_err(network) };
            visit.socket = context
                .limited(&ending, Duration::from_secs(2), connect)
                .await
                .ok();
        }
        if let Some(mut socket) = visit.socket.take() {
            let write = async {
                if is_early {
                    socket.write_all(CANCEL.as_bytes()).await.map_err(network)?;
                }
                socket.write_all(OFF.as_bytes()).await.map_err(network)
            };
            if context
                .limited(&ending, Duration::from_secs(1), write)
                .await
                .is_ok()
            {
                // A closed socket at once would discard the command.
                let drain = async {
                    let mut buffer = [0; 4096];
                    while socket.read(&mut buffer).await.map_err(network)? != 0 {}
                    Ok(())
                };
                let drained = context
                    .limited(&ending, Duration::from_millis(200), drain)
                    .await;
                if drained.is_ok() {
                    return true;
                }
            }
        }
        if self.send(OFF).await.is_err() {
            return false;
        }
        let confirmed = self
            .answer(&ending, Duration::from_secs(1), |answer| {
                (answer == b"*DEV#wifi#0#").then_some(())
            })
            .await;
        matches!(confirmed, Ok(Some(())))
    }
}

enum Frame {
    Ready,
    /// The number of the file, and the packet.
    Packet(u64, Packet),
    Other,
}

impl Frame {
    /// Finds the first message in the stream, and its length.
    fn parse(input: &[u8]) -> Result<Option<(usize, Self)>> {
        const LEAD: &[u8] = b"*DEV#";
        if !input.starts_with(&LEAD[..LEAD.len().min(input.len())]) {
            return Err(invalid("the Wi-Fi stream has a message without a start"));
        }
        let marks = if input.starts_with(PACKET) { 7 } else { 3 };
        let end = input
            .iter()
            .take(MAX_HEADER)
            .enumerate()
            .filter(|(_, byte)| **byte == b'#')
            .nth(marks - 1);
        let Some((end, _)) = end else {
            return if input.len() < MAX_HEADER {
                Ok(None)
            } else {
                Err(invalid("the Wi-Fi stream has a message without an end"))
            };
        };
        let end = end + 1;
        let head = &input[..end];
        if marks == 3 {
            let frame = if head == GREETING {
                Self::Ready
            } else {
                Self::Other
            };
            return Ok(Some((end, frame)));
        }
        let ([file, total, number, size, crc], _) = numbers(head, PACKET)
            .filter(|([_, _, _, size, _], _)| (1..=MAX_PAYLOAD).contains(size))
            .ok_or_else(|| invalid("the Wi-Fi stream has a malformed packet"))?;
        let end = end + size as usize;
        Ok(input[..].get(end - size as usize..end).map(|data| {
            (
                end,
                Self::Packet(file, Packet::new(total, number, crc, data)),
            )
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_data_must_name_a_reachable_wpa2_network() {
        let parse = |host: &str, port: &str, ssid: &str, password: &str| {
            let answer = format!("*DEV#wifi#1#{host}#{port}#{host}#{port}#{ssid}#{password}#");
            Access::parse(answer.as_bytes()).is_ok()
        };
        assert!(parse("192.168.43.1", "8080", "Note", "12345678"));
        assert!(parse("127.0.0.1", "8080", "Note-Emulator", "12345678"));
        assert!(!parse("127.0.0.1", "8080", "Note", "12345678"));
        for host in ["0.0.0.0", "224.0.0.1", "255.255.255.255", "note.local"] {
            assert!(!parse(host, "8080", "Note", "12345678"), "{host}");
        }
        for port in ["0", "65536", "+80", ""] {
            assert!(!parse("192.168.43.1", port, "Note", "12345678"), "{port}");
        }
        for ssid in [&"x".repeat(33)[..], "", "a\nb"] {
            assert!(!parse("192.168.43.1", "8080", ssid, "12345678"), "{ssid}");
        }
        for password in [&"x".repeat(64)[..], "1234567", "1234567\u{e9}"] {
            assert!(
                !parse("192.168.43.1", "8080", "Note", password),
                "{password}"
            );
        }
    }
}
