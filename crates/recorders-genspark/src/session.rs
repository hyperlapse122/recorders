use std::{path::Path, sync::Arc, time::Duration};

use futures_lite::future::or;
use recorders_core::{
    Battery, Context, Event, GattProfile, Link, Operation, Partial, Phase, RecorderError,
    Recording, Result, Session, Status, Storage, WriteKind, async_trait,
};

use crate::{
    advertised::Advertised,
    auth::Keys,
    live::{GensparkAudio, LiveSource},
    protocol::{Action, Decoder, Message, invalid},
    storage::Entry,
    take::{LATE_AUDIO, Stage, Take},
    wifi,
};

const SERVICE: &str = "06068d0c-6b97-11ef-b864-0240ac120002";
const COMMAND: &str = "06068d1c-6b97-11ef-b864-0241ac120002";
const NOTIFY: &str = "06068d2c-6b97-11ef-b864-0242ac120002";
const INFORMATION: &str = "06068d3c-6b97-11ef-b864-0243ac120002";
const BATTERY_SERVICE: &str = "0000180f-0000-1000-8000-00805f9b34fb";
const BATTERY_LEVEL: &str = "00002a19-0000-1000-8000-00805f9b34fb";

const OPEN_LIMIT: Duration = Duration::from_secs(15);
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(15);
/// The key command has to fit in one write.
const MIN_WRITE: usize = 45;
/// The quality of `Recorder::start`.
const DEFAULT_QUALITY: u8 = 1;
/// How often a silent recorder is asked for its battery level.
const BATTERY_INTERVAL: Duration = Duration::from_secs(30);
/// A pause within a message that ends one with optional fields.
const GAP: Duration = Duration::from_millis(100);

fn disconnected() -> RecorderError {
    RecorderError::Disconnected {
        reason: "the link to the recorder is closed".into(),
    }
}

pub(crate) struct GensparkSession {
    pub(crate) context: Context,
    pub(crate) recorder: Advertised,
    pub(crate) decoder: Decoder,
    pub(crate) take: Take,
    /// When the last recording on this link ended.
    ended_at: Option<Duration>,
    pub(crate) live: LiveSource,
    pub(crate) keys: Arc<Keys>,
    /// The last listing. File numbers are only valid until the next one.
    pub(crate) entries: Vec<Entry>,
    peripheral: String,
    /// `None` when a transfer over Wi-Fi did not get the link back.
    link: Option<Link>,
    max_write: usize,
    name: Option<String>,
    battery: Option<u8>,
    battery_at: Duration,
    /// The last state that the application got.
    published: Phase,
}

impl GensparkSession {
    pub(crate) fn new(
        context: Context,
        peripheral: String,
        recorder: Advertised,
        keys: Arc<Keys>,
    ) -> Self {
        Self {
            context,
            recorder,
            decoder: Decoder::default(),
            take: Take::default(),
            ended_at: None,
            live: LiveSource::default(),
            keys,
            entries: Vec::new(),
            peripheral,
            link: None,
            max_write: 0,
            name: None,
            battery: None,
            battery_at: Duration::ZERO,
            published: Phase::Idle,
        }
    }

    /// Opens the link and authenticates, in up to three attempts.
    pub(crate) async fn open(&mut self, operation: &Operation, register: bool) -> Result<()> {
        let mut pause = Duration::from_secs(2);
        for attempt in 1.. {
            match self.authenticate(operation, register).await {
                Ok(()) => break,
                Err(error) => {
                    self.close().await;
                    let may_pass = matches!(
                        error,
                        RecorderError::NoReply
                            | RecorderError::Disconnected { .. }
                            | RecorderError::Platform { .. }
                    );
                    if attempt == 3 || !may_pass {
                        return Err(error);
                    }
                }
            }
            self.context.sleep(operation, pause).await?;
            pause *= 2;
        }
        self.adopt_recording(operation).await?;
        self.publish();
        Ok(())
    }

    pub(crate) fn has_link(&self) -> bool {
        self.link.is_some()
    }

    /// Notes that the recorder dropped the link.
    pub(crate) fn lose_link(&mut self) {
        self.link = None;
    }

    /// Closes the link. Everything after it fails with `Disconnected`.
    pub(crate) async fn close(&mut self) {
        self.link = None;
        self.context.close().await;
    }

    async fn authenticate(&mut self, operation: &Operation, register: bool) -> Result<()> {
        self.decoder = Decoder::default();
        self.end_take();
        self.ended_at = None;
        let profile = GattProfile {
            service: SERVICE.into(),
            notify: NOTIFY.into(),
            write: COMMAND.into(),
        };
        let link = self
            .context
            .open(operation, &self.peripheral, &profile, OPEN_LIMIT)
            .await?;
        self.max_write = link.max_write(WriteKind::WithoutResponse).await?;
        if self.max_write < MIN_WRITE {
            return Err(RecorderError::Unsupported {
                reason: format!(
                    "the link carries {} bytes at once, and the recorder needs {MIN_WRITE}",
                    self.max_write
                ),
            });
        }
        self.link = Some(link);

        for command in self.keys.handshake(&self.recorder)? {
            operation.check()?;
            self.send(command).await?;
        }
        let deadline = self.context.now() + HANDSHAKE_LIMIT;
        let mut is_binding = false;
        let mut early = Vec::new();
        loop {
            let message = self.message(operation, deadline).await?;
            match message.ok_or(RecorderError::NoReply)? {
                Message::AppKey { accepted: false } => return Err(RecorderError::Unauthorized),
                Message::AppKey { accepted: true } if !is_binding => {
                    if !register {
                        break;
                    }
                    is_binding = true;
                    self.send("*APP#bound#1#").await?;
                }
                Message::Bound { accepted } if is_binding => {
                    if !accepted {
                        return Err(RecorderError::Unauthorized);
                    }
                    self.recorder.registered = true;
                    break;
                }
                message if early.len() < 64 => early.push(message),
                _ => return Err(invalid("the recorder did not answer the key")),
            }
        }
        self.name = self.read_name().await?;
        self.battery = self.read_battery().await?;
        for message in early {
            self.handle(message).await?;
        }
        Ok(())
    }

    /// Learns about a recording that is already active. The recorder announces
    /// it without being asked, right after it accepted the key.
    async fn adopt_recording(&mut self, operation: &Operation) -> Result<()> {
        let mut deadline = self.context.now() + Duration::from_millis(1500);
        while self.take.stage == Stage::Idle {
            match self.message(operation, deadline).await {
                Ok(Some(Message::OsType)) => deadline = deadline.min(self.context.now() + GAP),
                Ok(Some(message)) => drop(self.handle(message).await?),
                Ok(None) => break,
                Err(RecorderError::InvalidData { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    async fn read_name(&self) -> Result<Option<String>> {
        let Some(information) = self.read(SERVICE, INFORMATION).await? else {
            return Ok(None);
        };
        let information = String::from_utf8_lossy(&information);
        let fields: Vec<_> = information.trim_matches('\0').split(',').collect();
        let name = fields.get(5).filter(|_| fields.len() >= 7);
        Ok(name
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty()))
    }

    async fn read_battery(&mut self) -> Result<Option<u8>> {
        self.battery_at = self.context.now();
        let level = self.read(BATTERY_SERVICE, BATTERY_LEVEL).await?;
        // A missing level is not an empty battery.
        Ok(level
            .and_then(|level| level.first().copied())
            .filter(|percent| *percent <= 100))
    }

    /// Reads a value that a recorder may lack.
    async fn read(&self, service: &str, characteristic: &str) -> Result<Option<Vec<u8>>> {
        let link = self.link.as_ref().ok_or_else(disconnected)?;
        match link.read(service, characteristic).await {
            Ok(value) => Ok(Some(value)),
            Err(error @ RecorderError::Disconnected { .. }) => Err(error),
            Err(_) => Ok(None),
        }
    }

    pub(crate) async fn send(&self, command: impl AsRef<[u8]>) -> Result<()> {
        let command = command.as_ref();
        if !self.can_send(command) {
            return Err(RecorderError::Unsupported {
                reason: "the command is longer than the link allows".into(),
            });
        }
        let link = self.link.as_ref().ok_or_else(disconnected)?;
        link.write(command, WriteKind::WithoutResponse).await
    }

    pub(crate) fn can_send(&self, command: &[u8]) -> bool {
        command.len() <= self.max_write
    }

    /// Returns the next message, or `None` at the deadline. Loses nothing when
    /// it is dropped.
    ///
    /// Fails with `InvalidData` for a damaged message, and can then go on.
    pub(crate) async fn message(
        &mut self,
        operation: &Operation,
        deadline: Duration,
    ) -> Result<Option<Message>> {
        loop {
            if let Some(message) = self.decoder.next(false)? {
                return Ok(Some(message));
            }
            let now = self.context.now();
            if now >= deadline {
                return Ok(None);
            }
            let until = if self.decoder.is_partial() {
                deadline.min(now + GAP)
            } else {
                deadline
            };
            let link = self.link.as_mut().ok_or_else(disconnected)?;
            match link.receive(operation, Some(until)).await? {
                Some(data) => self.decoder.push(&data)?,
                None => {
                    if let Some(message) = self.decoder.next(true)? {
                        return Ok(Some(message));
                    }
                }
            }
        }
    }

    /// Follows what the recorder does. Returns an answer about storage or Wi-Fi.
    pub(crate) async fn handle(&mut self, message: Message) -> Result<Option<Vec<u8>>> {
        match message {
            Message::Storage(answer) => return Ok(Some(answer)),
            Message::Button { action, quality } => self.pressed(action, quality).await?,
            Message::Record {
                action: Action::Stop,
                file,
            } => {
                if self.take.is_ended_by(file.as_deref()) {
                    self.end_take();
                }
            }
            Message::Record { action, file } => self.reported(action, file),
            Message::RecordFile(file) => {
                if self.take.stage != Stage::Idle && self.take.file.is_none() {
                    self.take.file = Some(file);
                }
            }
            Message::Audio(packets) => self.heard(packets),
            Message::AppKey { .. } | Message::Bound { .. } | Message::OsType | Message::Other => {}
        }
        self.publish();
        Ok(None)
    }

    async fn pressed(&mut self, action: Action, quality: u8) -> Result<()> {
        if action != Action::Start && self.take.stage == Stage::Idle {
            return Ok(());
        }
        // The recorder waits for this, and acts alone when it does not come.
        self.send(action.command(quality)).await?;
        let stage = match action {
            Action::Start => {
                self.end_take();
                self.take.quality = quality;
                Stage::Starting
            }
            Action::Resume => {
                self.take.is_confirmed = false;
                Stage::Starting
            }
            Action::Pause => Stage::Paused,
            Action::Stop => Stage::Ending,
        };
        self.enter(stage);
        Ok(())
    }

    /// The recorder says that it records or pauses.
    fn reported(&mut self, action: Action, file: Option<String>) {
        if self.take.stage != Stage::Idle
            && let (Some(current), Some(file)) = (&self.take.file, &file)
            && current != file
        {
            self.end_take();
        }
        let is_new = self.take.stage == Stage::Idle;
        if file.is_some() {
            self.take.file = file;
        }
        self.take.is_confirmed = action != Action::Pause;
        match (action, self.take.stage) {
            (Action::Pause, _) => self.enter(Stage::Paused),
            // It was started without this connection, and the audio may be on its way.
            _ if is_new => self.enter(Stage::Recording),
            (_, Stage::Recording | Stage::Ending) => {}
            _ => self.enter(Stage::Starting),
        }
    }

    fn heard(&mut self, packets: Vec<Vec<u8>>) {
        // Audio can still arrive after a pause or a stop, also when the next start
        // or resume was already sent.
        let is_late = match self.take.stage {
            Stage::Recording | Stage::Silent => false,
            Stage::Starting => !self.take.is_confirmed,
            Stage::Paused | Stage::Ending => true,
            // The message that announced this recording was lost.
            Stage::Idle => self
                .ended_at
                .is_some_and(|ended| self.context.now() < ended + LATE_AUDIO),
        };
        if !is_late {
            self.enter(Stage::Recording);
            self.live.push(GensparkAudio::Packets { packets });
        }
    }

    pub(crate) fn enter(&mut self, stage: Stage) {
        self.take.stage = stage;
        self.take.since = self.context.now();
    }

    fn end_take(&mut self) {
        if self.take.stage != Stage::Idle {
            self.live.push(GensparkAudio::Ended);
            self.ended_at = Some(self.context.now());
        }
        self.take = Take::default();
    }

    fn publish(&mut self) {
        if let Some(phase) = self.take.phase()
            && phase != self.published
        {
            self.published = phase.clone();
            self.context.emit(Event::PhaseChanged { phase });
        }
    }

    /// Gives up on what the recorder did not confirm in time.
    fn expire(&mut self) {
        let now = self.context.now();
        if self.take.deadline().is_none_or(|deadline| now < deadline) {
            return;
        }
        if self.take.stage == Stage::Ending {
            // The button's stop needs no confirmation: it stops alone after a second.
            self.end_take();
        } else {
            self.enter(Stage::Silent);
            self.live.push(GensparkAudio::Silent);
        }
        self.publish();
    }

    /// Waits until a start or stop that the button began is over.
    async fn settle(&mut self, operation: &Operation) -> Result<()> {
        while self.take.is_changing() {
            let deadline = self.take.deadline().unwrap_or_default();
            self.follow(operation, deadline).await?;
            self.expire();
        }
        Ok(())
    }

    /// Handles at most one message until `deadline`.
    async fn follow(&mut self, operation: &Operation, deadline: Duration) -> Result<()> {
        match self.message(operation, deadline).await {
            Ok(Some(message)) => {
                self.handle(message).await?;
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(RecorderError::InvalidData { .. }) => {
                if self.take.stage != Stage::Idle {
                    self.live.push(GensparkAudio::Missed);
                }
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Fails while a recording is active. The recorder then does not serve files.
    pub(crate) async fn require_idle(&mut self, operation: &Operation) -> Result<()> {
        self.settle(operation).await?;
        if self.take.stage == Stage::Idle {
            Ok(())
        } else {
            Err(RecorderError::Busy)
        }
    }

    /// Sends a recording command until the recorder does it.
    async fn command(&mut self, operation: &Operation, action: Action) -> Result<Phase> {
        let limit = self.context.now() + Duration::from_secs(6);
        let mut is_confirmed = false;
        for _ in 0..4 {
            if !is_confirmed {
                self.send(action.command(self.take.quality)).await?;
            }
            let until = limit.min(self.context.now() + Duration::from_millis(1500));
            loop {
                let message = match self.message(operation, until).await {
                    Ok(Some(message)) => message,
                    Ok(None) => break,
                    Err(RecorderError::InvalidData { .. }) => continue,
                    Err(error) => return Err(error),
                };
                is_confirmed |=
                    matches!(&message, Message::Record { action: done, .. } if *done == action);
                self.handle(message).await?;
                let phase = match (action, self.take.stage) {
                    (Action::Stop, Stage::Idle)
                    | (Action::Start | Action::Resume, Stage::Recording)
                    | (Action::Pause, Stage::Paused) => self.take.phase(),
                    (_, Stage::Idle) => return Err(refused("the recording ended")),
                    _ => None,
                };
                if let Some(phase) = phase {
                    return Ok(phase);
                }
            }
        }
        if is_confirmed && matches!(action, Action::Start | Action::Resume) {
            self.enter(Stage::Silent);
            self.live.push(GensparkAudio::Silent);
            self.publish();
            return Err(refused(
                "it confirmed the command, but sent no audio; stop the recording",
            ));
        }
        // If it did hear the command after all, its audio will tell.
        match action {
            Action::Start => self.end_take(),
            Action::Resume => self.enter(Stage::Paused),
            Action::Pause | Action::Stop => {}
        }
        self.publish();
        Err(RecorderError::NoReply)
    }

    pub(crate) async fn start_with(&mut self, operation: &Operation, quality: u8) -> Result<Phase> {
        self.require_idle(operation).await?;
        if !self.recorder.registered {
            // It ignores the command without an owner.
            return Err(RecorderError::NotRegistered);
        }
        self.take.quality = quality;
        self.enter(Stage::Starting);
        self.command(operation, Action::Start).await
    }

    /// Opens the link again after Wi-Fi, for at least `patience`.
    pub(crate) async fn recover(
        &mut self,
        operation: &Operation,
        patience: Duration,
    ) -> Result<()> {
        let context = self.context.clone();
        let until = context.now() + patience;
        let command = operation.wind_down();
        // A cancelled download waits too, because the connection lives on. The end
        // of the connection does not.
        let closing = async {
            match operation.stopped().await {
                error @ RecorderError::Disconnected { .. } => Err(error),
                _ => std::future::pending().await,
            }
        };
        let reopen = async {
            loop {
                match self.open(&command, false).await {
                    Err(
                        RecorderError::NoReply
                        | RecorderError::Disconnected { .. }
                        | RecorderError::Platform { .. },
                    ) if context.now() < until => {}
                    result => return result,
                }
            }
        };
        or(closing, reopen).await
    }
}

pub(crate) fn refused(reason: &str) -> RecorderError {
    RecorderError::Refused {
        reason: reason.into(),
    }
}

#[async_trait(?Send)]
impl Session for GensparkSession {
    async fn listen(&mut self, operation: &Operation) -> Result<()> {
        loop {
            operation.check()?;
            self.expire();
            let battery_due = self.battery_at + BATTERY_INTERVAL;
            if self.context.now() >= battery_due {
                let level = self.read_battery().await?;
                if level != self.battery {
                    self.battery = level;
                    if let Some(battery) = battery(level) {
                        self.context.emit(Event::BatteryChanged { battery });
                    }
                }
                continue;
            }
            let deadline = self.take.deadline().unwrap_or(battery_due).min(battery_due);
            self.follow(operation, deadline).await?;
        }
    }

    async fn status(&mut self, operation: &Operation) -> Result<Status> {
        self.settle(operation).await?;
        self.battery = self.read_battery().await?;
        let storage = if self.take.stage == Stage::Idle {
            match self.capacity(operation).await {
                Ok(storage) => Some(storage),
                // The button was pressed just now.
                Err(RecorderError::Busy) => None,
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        self.settle(operation).await?;
        Ok(Status {
            name: self.name.clone(),
            firmware: None,
            battery: battery(self.battery),
            storage: storage.map(|[free, total]| Storage {
                free_bytes: free.saturating_mul(1024),
                total_bytes: total.saturating_mul(1024),
            }),
            phase: self.take.phase().unwrap_or(Phase::Idle),
        })
    }

    async fn start(&mut self, operation: &Operation) -> Result<Phase> {
        self.start_with(operation, DEFAULT_QUALITY).await
    }

    async fn pause(&mut self, operation: &Operation) -> Result<Phase> {
        self.settle(operation).await?;
        if !matches!(self.take.stage, Stage::Recording | Stage::Silent) {
            return Err(refused("it is not recording"));
        }
        self.command(operation, Action::Pause).await
    }

    async fn resume(&mut self, operation: &Operation) -> Result<Phase> {
        self.settle(operation).await?;
        if self.take.stage != Stage::Paused {
            return Err(refused("no recording is paused"));
        }
        self.take.is_confirmed = false;
        self.enter(Stage::Starting);
        self.command(operation, Action::Resume).await
    }

    async fn stop(&mut self, operation: &Operation) -> Result<Phase> {
        self.settle(operation).await?;
        if self.take.stage == Stage::Idle {
            return Ok(Phase::Idle);
        }
        self.enter(Stage::Ending);
        self.command(operation, Action::Stop).await
    }

    async fn recordings(&mut self, operation: &Operation) -> Result<Vec<Recording>> {
        self.require_idle(operation).await?;
        self.list(operation).await?;
        let mut found: Vec<_> = self
            .entries
            .iter()
            .map(|entry| entry.recording.clone())
            .collect();
        found.sort_by_key(|recording| std::cmp::Reverse(recording.started_at));
        Ok(found)
    }

    async fn fetch(
        &mut self,
        recording: &Recording,
        partial: &mut Partial,
        operation: &Operation,
    ) -> Result<()> {
        let mut number = self.file_number(recording)?;
        // Without a CRC-32 of the file, only a complete transfer can vouch for the
        // bytes that an earlier attempt left.
        let kept = recording.crc32.map_or(0, |_| partial.offset());
        let missing = partial.total() - kept;
        if let Some(hotspot) = self
            .context
            .select_transport(
                operation,
                recording,
                missing,
                self.recorder.has_wifi(),
                missing >= wifi::WORTHWHILE_BYTES,
            )
            .await?
        {
            self.fetch_over_wifi(number, recording, partial, operation, hotspot)
                .await?;
            if partial.is_complete() {
                return Ok(());
            }
            // The numbers can change while the access point is on.
            self.list(&operation.wind_down()).await?;
            number = self.file_number(recording)?;
        }
        self.fetch_over_bluetooth(number, recording, partial, operation)
            .await
    }

    fn finish(
        &mut self,
        recording: &Recording,
        partial: &Path,
        output: &Path,
    ) -> Result<&'static str> {
        crate::storage::finish(recording, partial, output)
    }

    async fn delete(&mut self, recording: &Recording, operation: &Operation) -> Result<()> {
        self.delete_file(recording, operation).await
    }
}

fn battery(level: Option<u8>) -> Option<Battery> {
    level.map(|percent| Battery {
        percent,
        charging: None,
    })
}
