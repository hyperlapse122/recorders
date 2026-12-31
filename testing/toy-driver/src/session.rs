use std::{
    fs,
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

use recorders_core::{
    Battery, Context, DiscoveredRecorder, Event, GattProfile, Link, Operation, Partial, Phase,
    RecorderError, Recording, Result, Session, Status, WriteKind, async_trait,
};

pub(crate) const REPLY_LIMIT: Duration = Duration::from_secs(5);
const OPEN_LIMIT: Duration = Duration::from_secs(15);
const BATTERY_SERVICE: &str = "0000180f-0000-1000-8000-00805f9b34fb";
const BATTERY_LEVEL: &str = "00002a19-0000-1000-8000-00805f9b34fb";

pub(crate) struct ToySession {
    pub(crate) context: Context,
    pub(crate) link: Link,
    pub(crate) recorder: DiscoveredRecorder,
    pin: String,
}

pub(crate) fn invalid(reason: &str) -> RecorderError {
    RecorderError::InvalidData {
        reason: reason.into(),
    }
}

fn phase(text: &str) -> Result<Phase> {
    let (name, id) = text.split_once(' ').unwrap_or((text, "-"));
    let id = (id != "-").then(|| id.to_owned());
    match name {
        "IDLE" => Ok(Phase::Idle),
        "RECORDING" => Ok(Phase::Recording { id }),
        "PAUSED" => Ok(Phase::Paused { id }),
        _ => Err(invalid("unknown phase")),
    }
}

fn recording(entry: &str) -> Option<Recording> {
    let mut words = entry.split(' ');
    let id = words.next()?.to_owned();
    let mut number = || words.next()?.parse::<u64>().ok();
    let bytes = number()?;
    let started_at = UNIX_EPOCH + Duration::from_millis(number()?);
    Some(Recording {
        id,
        bytes,
        started_at,
        duration: Some(Duration::from_millis(number()?)),
        crc32: Some(number()?.try_into().ok()?),
    })
}

impl ToySession {
    pub(crate) async fn open(
        context: &Context,
        recorder: &DiscoveredRecorder,
        pin: &str,
        operation: &Operation,
    ) -> Result<Self> {
        let mut session = Self {
            link: open_link(context, recorder, operation).await?,
            context: context.clone(),
            recorder: recorder.clone(),
            pin: pin.to_owned(),
        };
        session.greet(operation).await?;
        Ok(session)
    }

    /// Opens a new link after the recorder dropped the old one for Wi-Fi.
    pub(crate) async fn reopen(&mut self, operation: &Operation) -> Result<()> {
        self.link = open_link(&self.context, &self.recorder, operation).await?;
        self.greet(operation).await
    }

    async fn greet(&mut self, operation: &Operation) -> Result<()> {
        self.send(&format!("HELLO {}", self.pin)).await?;
        match self.reply(operation).await?.as_str() {
            "WELCOME" => Ok(()),
            "DENIED" => Err(RecorderError::Unauthorized),
            _ => Err(invalid("unexpected greeting")),
        }
    }

    pub(crate) async fn send(&self, command: &str) -> Result<()> {
        self.link
            .write(command.as_bytes(), WriteKind::WithResponse)
            .await
    }

    /// Returns the next frame that is not an event.
    pub(crate) async fn frame(&mut self, operation: &Operation) -> Result<Vec<u8>> {
        let deadline = self.context.now() + REPLY_LIMIT;
        loop {
            let frame = self
                .link
                .receive(operation, Some(deadline))
                .await?
                .ok_or(RecorderError::NoReply)?;
            if !self.event(&frame)? {
                return Ok(frame);
            }
        }
    }

    pub(crate) async fn reply(&mut self, operation: &Operation) -> Result<String> {
        String::from_utf8(self.frame(operation).await?).map_err(|_| invalid("not text"))
    }

    /// Sends a command and returns what follows `expected` in its reply.
    pub(crate) async fn ask(
        &mut self,
        operation: &Operation,
        command: &str,
        expected: &str,
    ) -> Result<String> {
        self.send(command).await?;
        let reply = self.reply(operation).await?;
        match reply.strip_prefix(expected) {
            Some(rest) => Ok(rest.trim_start().to_owned()),
            None => Err(invalid(&format!("{command} was answered with {reply}"))),
        }
    }

    fn event(&self, frame: &[u8]) -> Result<bool> {
        let Some(text) = frame.strip_prefix(b"EVENT ") else {
            return Ok(false);
        };
        let text = std::str::from_utf8(text).map_err(|_| invalid("not text"))?;
        self.context.emit(Event::PhaseChanged {
            phase: phase(text)?,
        });
        Ok(true)
    }

    async fn change_phase(&mut self, operation: &Operation, name: &str) -> Result<Phase> {
        let reply = self
            .ask(operation, &format!("PHASE {name}"), "PHASE")
            .await?;
        let phase = phase(&reply)?;
        self.context.emit(Event::PhaseChanged {
            phase: phase.clone(),
        });
        Ok(phase)
    }
}

async fn open_link(
    context: &Context,
    recorder: &DiscoveredRecorder,
    operation: &Operation,
) -> Result<Link> {
    let profile = GattProfile {
        service: "0000fee0-0000-1000-8000-00805f9b34fb".into(),
        notify: "0000fee1-0000-1000-8000-00805f9b34fb".into(),
        write: "0000fee2-0000-1000-8000-00805f9b34fb".into(),
    };
    context
        .open(
            operation,
            &recorder.advertisement.peripheral,
            &profile,
            OPEN_LIMIT,
        )
        .await
}

#[async_trait(?Send)]
impl Session for ToySession {
    async fn listen(&mut self, operation: &Operation) -> Result<()> {
        loop {
            if let Some(frame) = self.link.receive(operation, None).await?
                && !self.event(&frame)?
            {
                return Err(invalid("a reply without a command"));
            }
        }
    }

    async fn status(&mut self, operation: &Operation) -> Result<Status> {
        let reply = self.ask(operation, "STATUS", "PHASE").await?;
        let level = self.link.read(BATTERY_SERVICE, BATTERY_LEVEL).await?;
        Ok(Status {
            name: Some("Toy".into()),
            firmware: None,
            battery: level.first().map(|percent| Battery {
                percent: *percent,
                charging: None,
            }),
            storage: None,
            phase: phase(&reply)?,
        })
    }

    async fn start(&mut self, operation: &Operation) -> Result<Phase> {
        self.change_phase(operation, "RECORDING").await
    }

    async fn pause(&mut self, operation: &Operation) -> Result<Phase> {
        self.change_phase(operation, "PAUSED").await
    }

    async fn resume(&mut self, operation: &Operation) -> Result<Phase> {
        self.change_phase(operation, "RECORDING").await
    }

    async fn stop(&mut self, operation: &Operation) -> Result<Phase> {
        self.change_phase(operation, "IDLE").await
    }

    async fn recordings(&mut self, operation: &Operation) -> Result<Vec<Recording>> {
        self.send("LIST").await?;
        let mut found = Vec::new();
        loop {
            let reply = self.reply(operation).await?;
            if reply == "LISTED" {
                return Ok(found);
            }
            let entry = reply.strip_prefix("ENTRY ").and_then(recording);
            found.push(entry.ok_or_else(|| invalid("malformed listing"))?);
        }
    }

    async fn fetch(
        &mut self,
        recording: &Recording,
        partial: &mut Partial,
        operation: &Operation,
    ) -> Result<()> {
        self.transfer(recording, partial, operation).await
    }

    /// It stores the audio inverted, so the file differs from the stored bytes.
    fn finish(&mut self, _: &Recording, partial: &Path, output: &Path) -> Result<&'static str> {
        fs::read(partial)
            .map(|data| data.iter().map(|byte| !byte).collect::<Vec<_>>())
            .and_then(|data| fs::write(output, data))
            .map_err(|error| RecorderError::Storage {
                reason: error.to_string(),
            })?;
        Ok("toy")
    }

    async fn delete(&mut self, recording: &Recording, operation: &Operation) -> Result<()> {
        self.ask(
            operation,
            &format!("DELETE {}", recording.id),
            &format!("DELETED {}", recording.id),
        )
        .await?;
        Ok(())
    }
}
