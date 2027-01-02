use std::{
    fs,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use recorders_core::{
    Battery, Context, DiscoveredRecorder, Event, FetchQueue, GattProfile, Link, Operation, Partial,
    Phase, RecorderError, Recording, Result, Session, Status, Storage, WriteKind, async_trait,
};

use crate::{
    MODEL, PlaudAccount, audio, invalid,
    key_exchange::{self, Cipher, KEY_WANTED, KEYS, KeyPacket, SIGNATURE, Secrets},
    live::Live,
    transfer::Transfer,
    wifi,
    wire::{self, Changed, Command, FilePacket},
};

const ATTEMPTS: u32 = 3;
const PAUSE: Duration = Duration::from_secs(2);
const OPEN_LIMIT: Duration = Duration::from_secs(15);
/// Some Android phones refuse the first attempts at once, with GATT status 62,
/// 133, or 147.
const OPEN_ATTEMPTS: u32 = 6;
const OPEN_PAUSE: Duration = Duration::from_millis(400);
const SIGNATURE_LIMIT: Duration = Duration::from_secs(3);
const KEYS_LIMIT: Duration = Duration::from_secs(4);
const HELLO_LIMIT: Duration = Duration::from_secs(5);
pub(crate) const REPLY_LIMIT: Duration = Duration::from_secs(4);
/// Nothing can cancel a reconnect, so it must not take as long as a connect.
const RECONNECT_LIMIT: Duration = Duration::from_secs(30);

/// The connection to one Note Pro.
pub(crate) struct PlaudSession {
    pub(crate) context: Context,
    link: Link,
    pub(crate) cipher: Cipher,
    pub(crate) account: Arc<PlaudAccount>,
    pub(crate) recorder: DiscoveredRecorder,
    signature: Vec<u8>,
    pub(crate) firmware: u32,
    phase: Phase,
    last_list: u32,
    pub(crate) transfer: Option<Transfer>,
    pub(crate) live: Option<Live>,
    /// The recorder still has to hear that live audio ended.
    pub(crate) live_ended: bool,
    /// Where the recorder connects to over Wi-Fi.
    pub(crate) port: u16,
    /// From the reply that the access point is on until the event that it is off.
    pub(crate) wifi_is_on: bool,
    /// The recorder used Wi-Fi during this link.
    pub(crate) can_be_slow: bool,
}

pub(crate) fn refused(reason: &str) -> RecorderError {
    RecorderError::Refused {
        reason: reason.into(),
    }
}

pub(crate) fn unix_seconds() -> u32 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default().as_secs() as u32
}

/// Whether a reply is about `id`. A short reply matches, and then fails to parse.
fn is_about(frame: &[u8], id: u32) -> bool {
    frame.len() < 7 || wire::u32_at(frame, 3) == id
}

pub(crate) fn number(id: &str) -> Result<u32> {
    id.parse().map_err(|_| RecorderError::RecordingChanged)
}

/// Opens the link, and tries again when the platform fails at once.
async fn open_link(
    context: &Context,
    recorder: &DiscoveredRecorder,
    operation: &Operation,
) -> Result<Link> {
    let profile = GattProfile {
        service: wire::SERVICE.into(),
        notify: wire::NOTIFY.into(),
        write: wire::WRITE.into(),
    };
    let peripheral = &recorder.advertisement.peripheral;
    for _ in 1..OPEN_ATTEMPTS {
        match context
            .open(operation, peripheral, &profile, OPEN_LIMIT)
            .await
        {
            Err(RecorderError::Disconnected { .. } | RecorderError::Platform { .. }) => {
                context.sleep(operation, OPEN_PAUSE).await?;
            }
            result => return result,
        }
    }
    context
        .open(operation, peripheral, &profile, OPEN_LIMIT)
        .await
}

/// Waits for a packet of the key exchange.
async fn key_packet(
    context: &Context,
    link: &mut Link,
    operation: &Operation,
    limit: Duration,
    kinds: &[u16],
) -> Result<Vec<u8>> {
    let deadline = context.now() + limit;
    loop {
        let packet = link.receive(operation, Some(deadline)).await?;
        let packet = packet.ok_or(RecorderError::NoReply)?;
        if packet.len() >= 2 && kinds.contains(&wire::u16_at(&packet, 0)) {
            return Ok(packet);
        }
    }
}

/// Proves the account to the recorder, and returns the keys of the session.
async fn exchange_keys(
    context: &Context,
    link: &mut Link,
    operation: &Operation,
    account: &PlaudAccount,
    signature: &[u8],
) -> Result<Secrets> {
    for packet in KeyPacket::split(SIGNATURE, signature)? {
        link.write(&packet, WriteKind::WithResponse).await?;
    }
    // The recorder skips its question when it knows the account's key.
    let kinds = [KEY_WANTED, KEYS];
    let mut first = key_packet(context, link, operation, SIGNATURE_LIMIT, &kinds).await?;
    if wire::u16_at(&first, 0) == KEY_WANTED {
        for packet in key_exchange::public_key(account.key())? {
            link.write(&packet, WriteKind::WithResponse).await?;
        }
        first = key_packet(context, link, operation, KEYS_LIMIT, &[KEYS]).await?;
    }
    let total = KeyPacket::read(&first).map_or(1, |packet| packet.total);
    let mut packets = vec![first];
    while packets.len() < usize::from(total) {
        packets.push(key_packet(context, link, operation, KEYS_LIMIT, &[KEYS]).await?);
    }
    Secrets::unwrap(&KeyPacket::join(&packets)?, account.key())
}

impl PlaudSession {
    pub(crate) async fn connect(
        context: &Context,
        recorder: &DiscoveredRecorder,
        account: &Arc<PlaudAccount>,
        signature: &[u8],
        operation: &Operation,
    ) -> Result<Self> {
        let mut attempt = 1;
        let mut was_rejected = false;
        loop {
            let link = open_link(context, recorder, operation).await?;
            let begun = Self::begin(context, link, recorder, account, signature, operation).await;
            // The recorder is silent both when it rejects the account and when
            // a packet got lost, so a rejection counts from the second time on.
            match begun {
                Ok(session) => return Ok(session),
                Err(RecorderError::NoReply | RecorderError::Disconnected { .. })
                    if attempt < ATTEMPTS => {}
                Err(RecorderError::Unauthorized) if attempt < ATTEMPTS && !was_rejected => {
                    was_rejected = true;
                }
                Err(error) => return Err(error),
            }
            attempt += 1;
            context.sleep(operation, PAUSE).await?;
        }
    }

    /// Replaces the link by a new one. Give it an operation that nobody can
    /// cancel: the old link is closed first, so every failure ends the connection.
    pub(crate) async fn reconnect(&mut self, operation: &Operation) -> Result<()> {
        let context = &self.context;
        let new = Self::connect(
            context,
            &self.recorder,
            &self.account,
            &self.signature,
            operation,
        );
        let new = context.limited(operation, RECONNECT_LIMIT, new).await;
        let new = new.map_err(|error| RecorderError::Disconnected {
            reason: format!("the link could not be replaced after a Wi-Fi transfer: {error}"),
        })?;
        self.link = new.link;
        self.cipher = new.cipher;
        // It has followed the recorder since the hello.
        self.phase = new.phase;
        Ok(())
    }

    /// Names the account on a new link. The recorder allows 15 seconds for it.
    async fn begin(
        context: &Context,
        mut link: Link,
        recorder: &DiscoveredRecorder,
        account: &Arc<PlaudAccount>,
        signature: &[u8],
        operation: &Operation,
    ) -> Result<Self> {
        let secrets = exchange_keys(context, &mut link, operation, account, signature).await?;
        let mut session = Self {
            context: context.clone(),
            link,
            cipher: Cipher::new(secrets),
            account: account.clone(),
            recorder: recorder.clone(),
            signature: signature.to_vec(),
            firmware: 0,
            phase: Phase::Idle,
            last_list: 0,
            transfer: None,
            live: None,
            live_ended: false,
            port: wifi::PORT,
            wifi_is_on: false,
            can_be_slow: false,
        };
        let payload = wire::hello(account.id());
        let hello = session
            .ask_within(operation, HELLO_LIMIT, &wire::HELLO, &payload, |_| true)
            .await;
        // The recorder does not answer an account that it does not belong to.
        let hello = match hello {
            Err(RecorderError::NoReply) => return Err(RecorderError::Unauthorized),
            hello => hello?,
        };
        if hello.status != 0 {
            return Err(RecorderError::Unauthorized);
        }
        if hello.protocol != wire::PROTOCOL {
            return Err(RecorderError::Unsupported {
                reason: format!("the recorder speaks protocol {}", hello.protocol),
            });
        }
        session.firmware = hello.firmware;
        // Recordings get their ids from the clock.
        let offset = jiff::ZonedDateTime::now().offset().seconds() / 60;
        let payload = wire::set_time(unix_seconds(), offset as i16);
        session.ask(operation, &wire::SET_TIME, &payload).await?;
        Ok(session)
    }

    pub(crate) async fn send(&mut self, command: u16, payload: &[u8]) -> Result<()> {
        self.send_frame(&wire::frame(command, payload)).await
    }

    async fn send_frame(&mut self, frame: &[u8]) -> Result<()> {
        let packet = self.cipher.seal(frame)?;
        self.link.write(&packet, WriteKind::WithResponse).await
    }

    /// Waits for a frame. Returns `None` at the deadline.
    pub(crate) async fn receive(
        &mut self,
        operation: &Operation,
        deadline: Option<Duration>,
    ) -> Result<Option<Vec<u8>>> {
        while let Some(packet) = self.link.receive(operation, deadline).await? {
            if let Some(frame) = self.cipher.open(&packet) {
                return Ok(Some(frame));
            }
        }
        Ok(None)
    }

    /// Sends a command and waits for its reply. Handles whatever arrives before it.
    pub(crate) async fn ask<T>(
        &mut self,
        operation: &Operation,
        command: &Command<T>,
        payload: &[u8],
    ) -> Result<T> {
        self.ask_within(operation, REPLY_LIMIT, command, payload, |_| true)
            .await
    }

    /// Like [`ask`](Self::ask), for a command whose reply names the recording.
    pub(crate) async fn ask_about<T>(
        &mut self,
        operation: &Operation,
        limit: Duration,
        command: &Command<T>,
        id: u32,
        payload: &[u8],
    ) -> Result<T> {
        self.ask_within(operation, limit, command, payload, |frame| {
            is_about(frame, id)
        })
        .await
    }

    pub(crate) async fn ask_within<T>(
        &mut self,
        operation: &Operation,
        limit: Duration,
        command: &Command<T>,
        payload: &[u8],
        is_reply: impl Fn(&[u8]) -> bool,
    ) -> Result<T> {
        let deadline = self.context.now() + limit;
        self.send(command.request, payload).await?;
        loop {
            let frame = self.receive(operation, Some(deadline)).await?;
            let frame = frame.ok_or(RecorderError::NoReply)?;
            if wire::command_of(&frame) == Some(command.reply) && is_reply(&frame) {
                return command.parse(&frame);
            }
            self.handle(&frame).await?;
        }
    }

    /// Handles a frame that no command waits for.
    pub(crate) async fn handle(&mut self, frame: &[u8]) -> Result<()> {
        if let Some(answer) = wire::answer(frame) {
            return self.send_frame(&answer).await;
        }
        if let Some(packet) = FilePacket::read(frame) {
            if let Some(transfer) = &mut self.transfer {
                transfer.take(packet);
            } else if let Some(live) = &mut self.live
                && !live.take(packet)
            {
                self.live = None;
                self.live_ended = true;
            }
            return Ok(());
        }
        match wire::command_of(frame) {
            Some(9) => {
                if let Ok((charging, percent)) = wire::BATTERY.parse(frame) {
                    self.context.emit(Event::BatteryChanged {
                        battery: battery(charging, percent),
                    });
                }
            }
            Some(20) => self.follow(&wire::START.parse(frame), false),
            Some(21) => self.follow(&wire::PAUSE.parse(frame), true),
            Some(22) => self.follow(&wire::RESUME.parse(frame), false),
            Some(23) => self.set_phase(Phase::Idle),
            Some(wire::WIFI_CLOSED) => self.wifi_is_on = false,
            _ => {}
        }
        Ok(())
    }

    /// Follows a change that somebody made at the recorder.
    fn follow(&mut self, changed: &Result<Changed>, paused: bool) {
        if let Ok(changed) = changed
            && changed.status == 0
        {
            self.set_phase(active_phase(changed.id, paused));
        }
    }

    fn set_phase(&mut self, phase: Phase) {
        if self.phase != phase {
            self.phase = phase.clone();
            self.context.emit(Event::PhaseChanged { phase });
        }
    }

    pub(crate) async fn state(&mut self, operation: &Operation) -> Result<wire::State> {
        let state = self.ask(operation, &wire::STATE, &[]).await?;
        if state.active == 0 {
            self.set_phase(Phase::Idle);
        } else if self.active() != Some(state.active) {
            // The state does not tell whether it is paused. A pause ends with
            // the connection, so one from before it cannot be left.
            self.set_phase(active_phase(state.active, false));
        }
        Ok(state)
    }

    /// The recording that runs or is paused.
    pub(crate) fn active(&self) -> Option<u32> {
        match &self.phase {
            Phase::Idle => None,
            Phase::Recording { id } | Phase::Paused { id } => id.as_ref()?.parse().ok(),
        }
    }

    /// Fails with `Busy` while a recording is active.
    pub(crate) async fn require_idle(&mut self, operation: &Operation) -> Result<wire::State> {
        let state = self.state(operation).await?;
        if state.active == 0 {
            Ok(state)
        } else {
            Err(RecorderError::Busy)
        }
    }

    pub(crate) async fn require_active(&mut self, operation: &Operation) -> Result<u32> {
        match self.state(operation).await?.active {
            0 => Err(refused("no recording is active")),
            id => Ok(id),
        }
    }

    fn changed(&mut self, changed: Changed, paused: bool) -> Result<Phase> {
        let reason = match (changed.status, paused) {
            (0, _) => {
                self.follow(&Ok(changed), paused);
                return Ok(self.phase.clone());
            }
            (4, false) => return Err(RecorderError::Busy),
            (1, true) => "the recording is already paused",
            (3, true) => "no recording is active",
            (1, false) => "the storage is almost full",
            (2, false) => "a computer uses the USB disk",
            (3, false) => "the microphone did not start",
            (6, false) => "the recording is not paused",
            (7, false) => "the battery is empty",
            (8, false) => "the recorder updates its firmware",
            _ => "the recorder gave an unknown reason",
        };
        Err(refused(reason))
    }

    /// Reads something that `status` can do without. The recorder ignores
    /// commands that its firmware does not know, and a late reply is harmless
    /// here.
    pub(crate) async fn optional<T>(
        &mut self,
        operation: &Operation,
        command: &Command<T>,
        payload: &[u8],
        is_reply: impl Fn(&[u8]) -> bool,
    ) -> Result<Option<T>> {
        let reply = self
            .ask_within(operation, REPLY_LIMIT, command, payload, is_reply)
            .await;
        match reply {
            Ok(reply) => Ok(Some(reply)),
            Err(RecorderError::InvalidData { .. } | RecorderError::NoReply) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

fn active_phase(id: u32, paused: bool) -> Phase {
    let id = Some(id.to_string());
    if paused {
        Phase::Paused { id }
    } else {
        Phase::Recording { id }
    }
}

fn battery(charging: bool, percent: u8) -> Battery {
    Battery {
        percent,
        charging: Some(charging),
    }
}

#[async_trait(?Send)]
impl Session for PlaudSession {
    async fn listen(&mut self, operation: &Operation) -> Result<()> {
        loop {
            self.finish_live(operation).await?;
            let deadline = self.live.as_ref().map(Live::deadline);
            match self.receive(operation, deadline).await? {
                Some(frame) => self.handle(&frame).await?,
                None => self.end_live(Some(RecorderError::NoReply)),
            }
        }
    }

    async fn status(&mut self, operation: &Operation) -> Result<Status> {
        self.state(operation).await?;
        let battery_level = self
            .optional(operation, &wire::BATTERY, &[], |_| true)
            .await?;
        let storage = self
            .optional(operation, &wire::STORAGE, &[], |_| true)
            .await?;
        let name = self.optional(operation, &wire::NAME, &[], |_| true).await?;
        Ok(Status {
            // A recorder without a name advertises the product name.
            name: name.map(|name| if name.is_empty() { MODEL.into() } else { name }),
            firmware: Some(format!("V{}", self.firmware)),
            battery: battery_level.map(|(charging, percent)| battery(charging, percent)),
            storage: storage.map(|(free_bytes, total_bytes)| Storage {
                free_bytes,
                total_bytes,
            }),
            phase: self.phase.clone(),
        })
    }

    async fn start(&mut self, operation: &Operation) -> Result<Phase> {
        let changed = self
            .ask(operation, &wire::START, &wire::START_OR_STOP)
            .await?;
        self.changed(changed, false)
    }

    async fn pause(&mut self, operation: &Operation) -> Result<Phase> {
        let id = self.require_active(operation).await?;
        let payload = wire::pause_or_resume(id);
        let changed = self
            .ask_about(operation, REPLY_LIMIT, &wire::PAUSE, id, &payload)
            .await?;
        self.changed(changed, true)
    }

    async fn resume(&mut self, operation: &Operation) -> Result<Phase> {
        let id = self.require_active(operation).await?;
        let payload = wire::pause_or_resume(id);
        let changed = self
            .ask_about(operation, REPLY_LIMIT, &wire::RESUME, id, &payload)
            .await?;
        self.changed(changed, false)
    }

    async fn stop(&mut self, operation: &Operation) -> Result<Phase> {
        let id = self.require_active(operation).await?;
        let (stopped, _) = self
            .ask(operation, &wire::STOP, &wire::START_OR_STOP)
            .await?;
        self.set_phase(Phase::Idle);
        if stopped != id {
            return Err(invalid("the recorder stopped another recording"));
        }
        Ok(Phase::Idle)
    }

    async fn recordings(&mut self, operation: &Operation) -> Result<Vec<Recording>> {
        // It would not answer while a recording is active.
        self.require_idle(operation).await?;
        let mut entries = self.list(operation).await?;
        entries.reverse();
        Ok(entries
            .into_iter()
            .map(|(id, bytes)| Recording {
                id: id.to_string(),
                bytes: bytes.into(),
                started_at: UNIX_EPOCH + Duration::from_secs(id.into()),
                duration: None,
                crc32: None,
            })
            .collect())
    }

    /// Transfers over Bluetooth.
    async fn fetch(
        &mut self,
        recording: &Recording,
        partial: &mut Partial,
        operation: &Operation,
    ) -> Result<()> {
        let id = number(&recording.id)?;
        self.speed_up(partial.total() - partial.offset(), operation)
            .await?;
        self.download(id, partial, operation).await
    }

    async fn fetch_all(&mut self, queue: &mut FetchQueue, operation: &Operation) -> Result<()> {
        let missing = queue.remaining_bytes();
        let Some((first, _)) = queue.current() else {
            return Ok(());
        };
        let hotspot = self
            .context
            .select_transport(operation, first, missing, true, true)
            .await?;
        let tried_wifi = hotspot.is_some();
        if let Some(hotspot) = hotspot {
            self.download_over_wifi(queue, operation, hotspot).await?;
        }
        while let Some((recording, partial)) = queue.current() {
            // Unlike Wi-Fi, Bluetooth carries no file while the recorder records.
            let fetched = if tried_wifi && self.active().is_some() {
                Err(RecorderError::Busy)
            } else {
                self.fetch(recording, partial, operation).await
            };
            queue.finish(fetched)?;
        }
        Ok(())
    }

    fn finish(&mut self, _: &Recording, partial: &Path, output: &Path) -> Result<&'static str> {
        let storage = |error: std::io::Error| RecorderError::Storage {
            reason: error.to_string(),
        };
        let file = fs::read(partial).map_err(storage)?;
        let audio = audio::decode(file, self.account.key())?;
        fs::write(output, audio).map_err(storage)?;
        Ok("opus")
    }

    async fn delete(&mut self, recording: &Recording, operation: &Operation) -> Result<()> {
        let id = number(&recording.id)?;
        let (_, status) = self
            .ask_about(operation, REPLY_LIMIT, &wire::DELETE, id, &id.to_le_bytes())
            .await?;
        match status {
            0 => Ok(()),
            1 => Err(RecorderError::Busy),
            _ => Err(refused("the recorder did not delete the recording")),
        }
    }
}

impl PlaudSession {
    /// Reads all pages of the list, oldest recording first.
    async fn list(&mut self, operation: &Operation) -> Result<Vec<(u32, u32)>> {
        // Late pages of an earlier request must not match.
        let request = unix_seconds().max(self.last_list.wrapping_add(1));
        self.last_list = request;
        self.send(wire::LIST.request, &wire::list(request)).await?;
        let mut deadline = self.context.now() + REPLY_LIMIT;
        let mut entries = Vec::new();
        let mut total = None;
        loop {
            let Some(frame) = self.receive(operation, Some(deadline)).await? else {
                // The connection stays usable, because a late page has another number.
                return Err(refused(
                    "the recorder sent no complete list; a computer may use its USB disk",
                ));
            };
            if wire::command_of(&frame) != Some(wire::LIST.reply) || !is_about(&frame, request) {
                self.handle(&frame).await?;
                if self.active().is_some() {
                    return Err(RecorderError::Busy);
                }
                continue;
            }
            let page = wire::LIST.parse(&frame)?;
            if usize::from(page.index) != entries.len() {
                continue;
            }
            let expected = *total.get_or_insert(page.total);
            entries.extend(&page.entries);
            if page.total != expected || entries.len() > usize::from(expected) {
                return Err(invalid("the pages of the list contradict each other"));
            }
            if entries.len() == usize::from(expected) {
                return Ok(entries);
            }
            if !page.entries.is_empty() {
                deadline = self.context.now() + REPLY_LIMIT;
            }
        }
    }
}
