//! Downloads over the recorder's own access point.
//!
//! The phone chooses the password over Bluetooth and joins the network. The
//! recorder then connects to a WebSocket server on the phone. The Bluetooth link
//! stays up all the time, and only a command there turns the access point off.

use std::{
    future::Future,
    net::{Ipv4Addr, TcpListener, TcpStream},
    pin::pin,
    sync::Arc,
    time::Duration,
};

use async_io::Async;
use async_tungstenite::{
    WebSocketStream, accept_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use futures_lite::{StreamExt, future::or};
use recorders_core::{Hotspot, HotspotAccess, Operation, Partial, RecorderError, Result};
use serde_json::{Value, json};

use crate::{
    invalid,
    key_exchange::Cipher,
    pdu::{self, Pdu},
    session::{PlaudSession, REPLY_LIMIT, refused, unix_seconds},
    transfer::DATA_LIMIT,
    wire,
};

/// Where the recorder connects to. It has no command for another port.
pub(crate) const PORT: u16 = 8081;

/// The fewest missing bytes for which Wi-Fi is worth its interruption.
///
/// Measured: the fastest Bluetooth transfer ran at 83 KB a second. The slowest
/// join took 28 seconds, leaving took 2, and Wi-Fi carried 1.7 MB a second. It
/// therefore wins when `n / 83_000 > 30 + n / 1_700_000`, which is from about
/// 2.6 MB, or ten minutes of audio.
pub(crate) const WORTHWHILE_BYTES: u64 = 2_600_000;

/// Platforms wait up to a minute for the person and the network.
const JOIN_LIMIT: Duration = Duration::from_secs(70);
/// The recorder tries again and again, and got through within two seconds.
const CONNECT_LIMIT: Duration = Duration::from_secs(15);
/// The longest that one connection may take until the recorder's first message.
const HELLO_LIMIT: Duration = Duration::from_secs(5);
const CLOSE_LIMIT: Duration = Duration::from_secs(2);
/// The access point was off 1.6 seconds after the command.
const CLOSED_LIMIT: Duration = Duration::from_secs(4);
/// A command took 30 to 45 ms on a fast link, and 570 to 730 on a slow one.
const FAST_REPLY: Duration = Duration::from_millis(250);
/// An Android phone needed 4.4 seconds until its link was fast again.
const SETTLE_LIMIT: Duration = Duration::from_secs(5);
/// A slow link carries this much in the time that a new one takes.
const WORTH_A_LINK: u64 = 40_000;
/// The recorder sends about 8,700 bytes at once.
const MAX_MESSAGE: usize = 64 * 1024;
/// All recordings of a Note Pro are of this kind. It did not check the value.
const SCENE: u8 = 1;

fn network(error: impl std::fmt::Display) -> RecorderError {
    RecorderError::Platform {
        reason: format!("the Wi-Fi connection to the recorder failed: {error}"),
    }
}

fn listen(port: u16) -> Result<Async<TcpListener>> {
    Async::<TcpListener>::bind((Ipv4Addr::UNSPECIFIED, port)).map_err(network)
}

/// A new password for each transfer.
fn password() -> Result<[u8; wire::WIFI_PASSWORD]> {
    const CHARACTERS: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut password = [0; wire::WIFI_PASSWORD];
    getrandom::fill(&mut password).map_err(|error| RecorderError::Platform {
        reason: error.to_string(),
    })?;
    Ok(password.map(|byte| CHARACTERS[usize::from(byte % 64)]))
}

/// The encrypted connection that the recorder made.
struct Channel {
    socket: WebSocketStream<Async<TcpStream>>,
    cipher: Cipher,
}

impl Channel {
    /// Waits for the recorder. Only the recorder can encrypt the first message.
    async fn accept(listener: &Async<TcpListener>, cipher: Cipher) -> Result<Self> {
        let (stream, _) = listener.accept().await.map_err(network)?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let socket = accept_async_with_config(stream, Some(config));
        let socket = socket.await.map_err(network)?;
        let mut channel = Self { socket, cipher };
        channel.receive().await?;
        Ok(channel)
    }

    async fn receive(&mut self) -> Result<Pdu> {
        loop {
            match self.socket.next().await {
                Some(Ok(Message::Binary(packet))) => {
                    let message = self.cipher.open(&packet);
                    return Pdu::read(
                        &message.ok_or_else(|| invalid("a Wi-Fi message is damaged"))?,
                    );
                }
                Some(Ok(Message::Close(_))) | None => return Err(network("it was closed")),
                Some(Ok(_)) => {}
                Some(Err(error)) => return Err(network(error)),
            }
        }
    }

    async fn send(&mut self, command: u16, fields: Value) -> Result<()> {
        let packet = self.cipher.seal(&Pdu::new(command, fields).encode()?)?;
        let sent = self.socket.send(Message::Binary(packet.into())).await;
        sent.map_err(network)
    }

    /// Waits for an answer or for data, and keeps the connection alive.
    async fn next(&mut self) -> Result<Pdu> {
        loop {
            let message = self.receive().await?;
            match message.command {
                pdu::HELLO => {}
                pdu::HEARTBEAT => self.send(pdu::HEARTBEAT, Value::Null).await?,
                pdu::FAILED => return Err(refused("it does not accept a Wi-Fi command")),
                _ => return Ok(message),
            }
        }
    }

    /// Sends a command and waits until the recorder accepts it.
    async fn ask(&mut self, command: u16, fields: Value) -> Result<()> {
        self.send(command, fields).await?;
        loop {
            let answer = self.next().await?;
            if answer.command == command {
                return match answer.number("status") {
                    Some(0) => Ok(()),
                    _ => Err(refused("it does not send this recording over Wi-Fi")),
                };
            }
        }
    }
}

/// One use of the access point.
struct Visit<'a> {
    session: &'a mut PlaudSession,
    operation: &'a Operation,
    has_bluetooth: bool,
}

impl PlaudSession {
    /// Transfers what is missing.
    ///
    /// Succeeds with an incomplete file when Bluetooth should do the rest.
    pub(crate) async fn download_over_wifi(
        &mut self,
        id: u32,
        partial: &mut Partial,
        operation: &Operation,
        hotspot: Arc<dyn Hotspot>,
    ) -> Result<()> {
        self.finish_live(operation).await?;
        operation.check()?;
        // Another program can use the port. Find out before anything changes.
        if listen(self.port).is_err() {
            return Ok(());
        }
        let mut visit = Visit {
            session: self,
            operation,
            has_bluetooth: true,
        };
        let result = visit.transfer(id, partial, hotspot).await;
        visit.switch_off().await;
        visit.session.context.leave().await;
        visit.wait_until_off().await;
        let has_bluetooth = visit.has_bluetooth;
        if partial.is_complete() {
            // The next call finds out when the link is down.
            return Ok(());
        }
        operation.check()?;
        match result {
            // Bluetooth would not change that.
            Err(error @ RecorderError::Storage { .. }) => Err(error),
            _ if !has_bluetooth => Err(RecorderError::Disconnected {
                reason: "the Bluetooth link ended during a Wi-Fi transfer".into(),
            }),
            _ => Ok(()),
        }
    }
}

impl PlaudSession {
    /// Makes Bluetooth fast again after the recorder used Wi-Fi.
    ///
    /// The recorder slows the link down while its access point is on. Phones
    /// and Macs return to the earlier speed within seconds. On Linux the link
    /// stayed 15 times slower, and only a new one was fast.
    pub(crate) async fn speed_up(&mut self, missing: u64, operation: &Operation) -> Result<()> {
        // Another command must not get the reply to a cancelled one.
        let asking = operation.wind_down();
        let deadline = self.context.now() + SETTLE_LIMIT;
        while self.can_be_slow && missing >= WORTH_A_LINK {
            operation.check()?;
            let start = self.context.now();
            // A paused recording would end with the link.
            self.require_idle(&asking).await?;
            if self.context.now() - start < FAST_REPLY {
                self.can_be_slow = false;
            } else if start >= deadline {
                self.reconnect(&asking).await?;
                self.can_be_slow = false;
                // Nobody heard of a recording that started between the links.
                self.require_idle(&asking).await?;
            }
        }
        operation.check()
    }
}

impl Visit<'_> {
    async fn transfer(
        &mut self,
        id: u32,
        partial: &mut Partial,
        hotspot: Arc<dyn Hotspot>,
    ) -> Result<()> {
        let password = password()?;
        self.switch_on(&password).await?;

        let suffix = self.session.recorder.serial.get(12..).unwrap_or_default();
        let access =
            HotspotAccess::new(format!("Plaud{suffix}"), String::from_utf8_lossy(&password));
        let context = self.session.context.clone();
        let join = context.join_with(self.operation, hotspot, access, JOIN_LIMIT);
        self.beside_bluetooth(JOIN_LIMIT, join).await?;

        let mut channel = self.connect().await?;
        let token = wire::hello(self.session.account.id());
        let token = String::from_utf8_lossy(&token[3..]);
        let fields = json!({ "token": token, "stamp": unix_seconds() });
        self.beside_bluetooth(REPLY_LIMIT, channel.ask(pdu::HANDSHAKE, fields))
            .await?;
        let fields = json!({
            "session": id,
            "scene": SCENE,
            "start": partial.offset(),
            "end": partial.total(),
        });
        self.beside_bluetooth(REPLY_LIMIT, channel.ask(pdu::FETCH, fields))
            .await?;
        self.receive_file(&mut channel, id, partial).await
    }

    async fn switch_on(&mut self, password: &[u8; wire::WIFI_PASSWORD]) -> Result<()> {
        // The replies must not arrive after the end of the visit.
        let opening = self.operation.wind_down();
        let payload = wire::open_wifi(password);
        let session = &mut *self.session;
        let mut status = session.ask(&opening, &wire::OPEN_WIFI, &payload).await?;
        if status == wire::WIFI_IS_ON {
            // It is from the transfer before, or from a program that crashed.
            let ended = session.ask(&opening, &wire::END_WIFI, &wire::CLOSE).await;
            match ended {
                // It can be off already.
                Ok(()) | Err(RecorderError::NoReply) => {}
                Err(error) => return Err(error),
            }
            status = session.ask(&opening, &wire::OPEN_WIFI, &payload).await?;
        }
        match status {
            0 => {
                self.session.wifi_is_on = true;
                self.session.can_be_slow = true;
                Ok(())
            }
            _ => Err(refused("it does not turn its Wi-Fi on")),
        }
    }

    /// Lets the recorder in. On Android, a socket reaches the recorder's network
    /// only when it was made after the phone joined.
    async fn connect(&mut self) -> Result<Channel> {
        let listener = listen(self.session.port)?;
        let deadline = self.session.context.now() + CONNECT_LIMIT;
        loop {
            let cipher = self.session.cipher.for_wifi();
            let accept = Channel::accept(&listener, cipher);
            let result = self.beside_bluetooth(HELLO_LIMIT, accept).await;
            if result.is_ok() || self.session.context.now() >= deadline {
                return result;
            }
            // Somebody else connected, or nobody yet.
            self.operation.check()?;
        }
    }

    async fn receive_file(
        &mut self,
        channel: &mut Channel,
        id: u32,
        partial: &mut Partial,
    ) -> Result<()> {
        let mut deadline = self.session.context.now() + DATA_LIMIT;
        while !partial.is_complete() {
            let left = deadline.saturating_sub(self.session.context.now());
            let message = self.beside_bluetooth(left, channel.next()).await?;
            if message.command != pdu::DATA || message.number("session") != Some(id) {
                continue;
            }
            let size = message.number("length").map(|size| size as usize);
            let offset = message.number("offset").map(u64::from);
            if size != Some(message.data.len()) || offset != Some(partial.offset()) {
                return Err(invalid("a part of the recording is missing"));
            }
            partial.write(partial.offset(), &message.data)?;
            deadline = self.session.context.now() + DATA_LIMIT;
        }
        Ok(())
    }

    /// Awaits `future` for at most `limit`, and follows the recorder over
    /// Bluetooth meanwhile, as long as that link is up.
    async fn beside_bluetooth<T>(
        &mut self,
        limit: Duration,
        future: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        enum Turn<T> {
            Wifi(Result<T>),
            Bluetooth(Result<Option<Vec<u8>>>),
        }
        let deadline = self.session.context.now() + limit;
        let mut future = pin!(future);
        while self.has_bluetooth {
            // Bluetooth first: the socket can be ready all the time.
            let bluetooth = async {
                Turn::Bluetooth(self.session.receive(self.operation, Some(deadline)).await)
            };
            let turn = or(bluetooth, async { Turn::Wifi((&mut future).await) }).await;
            match turn {
                Turn::Wifi(result) => return result,
                Turn::Bluetooth(Ok(None)) => return Err(RecorderError::NoReply),
                Turn::Bluetooth(Ok(Some(frame))) => self.follow(&frame).await,
                Turn::Bluetooth(Err(_)) => {
                    self.operation.check()?;
                    self.has_bluetooth = false;
                }
            }
        }
        let context = self.session.context.clone();
        let left = deadline.saturating_sub(context.now());
        context.limited(self.operation, left, future).await
    }

    async fn follow(&mut self, frame: &[u8]) {
        self.has_bluetooth = self.session.handle(frame).await.is_ok();
    }

    /// Turns the access point off. Without a Bluetooth link, the recorder does
    /// it on its own when nobody uses the network.
    async fn switch_off(&mut self) {
        let ending = self.operation.wind_down();
        // A second try, because the first can get lost.
        for _ in 0..2 {
            if !self.has_bluetooth {
                return;
            }
            let session = &mut *self.session;
            let closed = session
                .ask_within(
                    &ending,
                    CLOSE_LIMIT,
                    &wire::CLOSE_WIFI,
                    &wire::CLOSE,
                    |_| true,
                )
                .await;
            match closed {
                Err(RecorderError::NoReply) => {}
                closed => {
                    // The reply that it was on can have got lost.
                    self.session.wifi_is_on |= matches!(closed, Ok(0));
                    self.has_bluetooth = closed.is_ok();
                    return;
                }
            }
        }
    }

    /// The recorder accepts a Bluetooth transfer while the access point closes,
    /// and then drops it.
    async fn wait_until_off(&mut self) {
        let ending = self.operation.wind_down();
        let deadline = self.session.context.now() + CLOSED_LIMIT;
        while self.session.wifi_is_on && self.has_bluetooth {
            match self.session.receive(&ending, Some(deadline)).await {
                Ok(Some(frame)) => self.follow(&frame).await,
                Ok(None) => return,
                Err(_) => self.has_bluetooth = false,
            }
        }
    }
}
