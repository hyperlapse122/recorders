use std::{
    fs::{self, File},
    io::{self, BufWriter, ErrorKind},
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

use recorders_core::{Operation, Partial, RecorderError, Recording, Result};
use serde_json::Value;

use crate::{
    ogg,
    protocol::{Packet, decimal, invalid, is_file_name, numbers},
    session::{GensparkSession, refused},
    take::Stage,
};

const ANSWER_LIMIT: Duration = Duration::from_secs(3);
const PACKET_LIMIT: Duration = Duration::from_millis(1500);
/// How long the recorder may pause within a message. On a weak link, pauses of
/// 1.6 seconds were measured in a packet of 24 KB.
pub(crate) const QUIET_LIMIT: Duration = Duration::from_secs(5);
/// How often a request is sent before the driver gives up.
pub(crate) const TRIES: usize = 4;
const MAX_LIST: u64 = 16 * 1024 * 1024;

/// One recording of the listing.
pub(crate) struct Entry {
    pub(crate) recording: Recording,
    /// Whether the recorder listed a size, times, and a CRC-32 that make sense.
    is_complete: bool,
    /// The number that requests use instead of the name.
    number: Option<u64>,
}

impl Entry {
    fn parse(entry: &Value) -> Option<Self> {
        let id = entry
            .get("name")?
            .as_str()
            .filter(|name| !name.is_empty())?;
        let number = unsigned(entry.get("sn"));
        let incomplete = Recording {
            id: id.to_owned(),
            bytes: 0,
            started_at: UNIX_EPOCH,
            duration: None,
            crc32: None,
        };
        let recording = Self::details(entry, &incomplete);
        Some(Self {
            is_complete: recording.is_some(),
            recording: recording.unwrap_or(incomplete),
            number,
        })
    }

    /// The start and the duration together say when it ended, in whole seconds.
    fn details(entry: &Value, incomplete: &Recording) -> Option<Recording> {
        let bytes = unsigned(entry.get("size")).filter(|bytes| *bytes > 0)?;
        let start = unsigned(entry.get("start_time")).filter(|start| *start > 0)?;
        let length = unsigned(entry.get("end_time"))?.checked_sub(start)?;
        let crc32 = match entry.get("crc") {
            None | Some(Value::Null) => None,
            crc => Some(u32::try_from(unsigned(crc)?).ok()?),
        };
        Some(Recording {
            bytes,
            started_at: UNIX_EPOCH.checked_add(Duration::from_secs(start))?,
            duration: Some(Duration::from_secs(length)),
            crc32,
            ..incomplete.clone()
        })
    }
}

/// The recorder writes numbers as JSON numbers or as text.
fn unsigned(value: Option<&Value>) -> Option<u64> {
    let number = match value? {
        Value::String(text) => decimal(text.as_bytes())?,
        value => value.as_u64()?,
    };
    (number < 1 << 53).then_some(number)
}

/// What a packet belongs to.
#[derive(Clone, Copy)]
enum Source {
    Listing { packets: u64 },
    File { number: u64 },
}

impl Source {
    /// `status` is 0 for a first request, 1 after a packet with a wrong CRC, and
    /// 2 after one that did not arrive.
    fn request(self, status: u8, packet: u64) -> String {
        match self {
            Self::Listing { .. } => format!("*APP#listreq#{status}#{packet}#"),
            Self::File { number } => file_request("opusfile", status, number, packet),
        }
    }

    fn parse(self, wanted: u64, answer: &[u8]) -> Option<Packet> {
        let (total, packet, size, crc, data) = match self {
            Self::Listing { packets } => {
                let ([packet, size, crc], data) = numbers(answer, b"*DEV#listreq#")?;
                (packets, packet, size, crc, data)
            }
            Self::File { number } => {
                let ([file, total, packet, size, crc], data) = numbers(answer, b"*DEV#opusfile#")?;
                if file != number {
                    return None;
                }
                (total, packet, size, crc, data)
            }
        };
        (packet == wanted && size > 0).then(|| Packet::new(total, packet, crc, data))
    }
}

pub(crate) fn file_request(command: &str, status: u8, file: u64, packet: u64) -> String {
    format!("*APP#{command}#{status}#{file}#{packet}#0#0#")
}

/// Places the packets of a file, all of which but the last have the same width.
pub(crate) struct Layout {
    width: u64,
    packets: u64,
    bytes: u64,
}

impl Layout {
    /// The first packet shows the width. It differs between Bluetooth and Wi-Fi.
    pub(crate) fn new(first: &Packet, bytes: u64) -> Self {
        let width = first.data.len() as u64;
        Self {
            width,
            packets: bytes.div_ceil(width),
            bytes,
        }
    }

    /// The packet that contains the byte at `offset`.
    pub(crate) fn packet_at(&self, offset: u64) -> u64 {
        offset / self.width + 1
    }

    /// Where the packet belongs in the file, and its bytes of the file.
    ///
    /// The recorder counts what it sent, not where it is. After a download left
    /// packets out, it fills the last one up to the full width. The CRC-32 of the
    /// file covers this, because only a download with one leaves packets out.
    pub(crate) fn place<'a>(&self, packet: &'a Packet) -> Result<(u64, &'a [u8])> {
        let position = packet.number.saturating_sub(1).saturating_mul(self.width);
        let length = packet.data.len() as u64;
        if packet.total != self.packets
            || !(1..=self.packets).contains(&packet.number)
            || (length != self.width && length != self.bytes - position)
        {
            return Err(invalid("a packet does not fit into the recording"));
        }
        let length = length.min(self.bytes - position);
        Ok((position, &packet.data[..length as usize]))
    }

    pub(crate) fn packets(&self) -> u64 {
        self.packets
    }
}

impl GensparkSession {
    /// Waits for an answer to begin. Once a message arrives, only a silence of
    /// `QUIET_LIMIT` ends the wait. Fails with `Busy` when a recording starts.
    pub(crate) async fn answer<T>(
        &mut self,
        operation: &Operation,
        limit: Duration,
        parse: impl Fn(&[u8]) -> Option<T>,
    ) -> Result<Option<T>> {
        let mut deadline = self.context.now() + limit;
        let mut incoming = self.decoder.incoming();
        loop {
            let now = self.context.now();
            if now >= deadline {
                return Ok(None);
            }
            let slice = deadline.min(now + Duration::from_millis(100));
            if let Some(message) = self.message(operation, slice).await? {
                if let Some(answer) = self.handle(message).await?
                    && let Some(value) = parse(&answer)
                {
                    return Ok(Some(value));
                }
                if self.take.stage != Stage::Idle {
                    return Err(RecorderError::Busy);
                }
            }
            let current = self.decoder.incoming();
            if current.is_some() && current != incoming {
                deadline = deadline.max(self.context.now() + QUIET_LIMIT);
            }
            incoming = current;
        }
    }

    /// Sends a question until its answer arrives.
    async fn ask<const N: usize>(
        &mut self,
        operation: &Operation,
        question: &str,
        answer: &[u8],
        is_valid: impl Fn(&[u64; N]) -> bool,
    ) -> Result<[u64; N]> {
        let mut is_asked = false;
        for _ in 0..TRIES {
            if !is_asked {
                self.send(question).await?;
            }
            let parse = |message: &[u8]| {
                let (numbers, rest) = numbers(message, answer)?;
                (rest.is_empty() && is_valid(&numbers)).then_some(numbers)
            };
            is_asked = match self.answer(operation, ANSWER_LIMIT, parse).await {
                Ok(Some(numbers)) => return Ok(numbers),
                Ok(None) => {
                    self.decoder.abandon();
                    false
                }
                // The answer may follow the damaged message.
                Err(RecorderError::InvalidData { .. }) => true,
                Err(error) => return Err(error),
            };
        }
        Err(RecorderError::NoReply)
    }

    /// The free and the total space in units of 1,024 bytes.
    pub(crate) async fn capacity(&mut self, operation: &Operation) -> Result<[u64; 2]> {
        // The recorder first sends zeros while it measures.
        self.ask(operation, "*APP#mem#", b"*DEV#mem#", |[free, total]| {
            *total > 0 && free <= total
        })
        .await
    }

    /// Reads the listing into `entries`.
    pub(crate) async fn list(&mut self, operation: &Operation) -> Result<()> {
        self.entries.clear();
        let [bytes, packets] = self
            .ask(operation, "*APP#getlist#", b"*DEV#flist#", |_| true)
            .await?;
        if bytes > MAX_LIST || packets > bytes || (bytes > 0 && packets == 0) {
            return Err(invalid("the listing has an impossible size"));
        }
        if bytes == 0 {
            return Ok(());
        }
        let mut listing = Vec::new();
        for number in 1..=packets {
            let source = Source::Listing { packets };
            listing.extend(self.packet(operation, source, number).await?.data);
            if listing.len() as u64 > bytes {
                break;
            }
        }
        self.send("*APP#listreq#0#0#").await?;
        if listing.len() as u64 != bytes {
            return Err(invalid("the listing has another size than announced"));
        }
        let listing: Vec<Value> =
            serde_json::from_slice(&listing).map_err(|_| invalid("the listing is not JSON"))?;
        self.entries = listing
            .iter()
            .map(|entry| Entry::parse(entry).ok_or_else(|| invalid("a recording has no name")))
            .collect::<Result<_>>()?;
        Ok(())
    }

    /// Requests one packet until it arrives intact.
    async fn packet(
        &mut self,
        operation: &Operation,
        source: Source,
        number: u64,
    ) -> Result<Packet> {
        let mut status = 0;
        let mut is_damaged = false;
        for _ in 0..TRIES {
            self.send(source.request(status, number)).await?;
            let parse = |answer: &[u8]| source.parse(number, answer);
            status = match self.answer(operation, PACKET_LIMIT, parse).await {
                Ok(Some(packet)) if packet.is_intact => return Ok(packet),
                Ok(Some(_)) => {
                    is_damaged = true;
                    1
                }
                Ok(None) => {
                    self.decoder.abandon();
                    2
                }
                Err(RecorderError::InvalidData { .. }) => {
                    is_damaged = true;
                    2
                }
                Err(error) => return Err(error),
            };
        }
        Err(if is_damaged {
            invalid("a packet arrived damaged every time")
        } else {
            RecorderError::NoReply
        })
    }

    /// Finds the file number of a recording in the last listing.
    pub(crate) fn file_number(&self, recording: &Recording) -> Result<u64> {
        let mut same = self
            .entries
            .iter()
            .filter(|entry| entry.recording.id == recording.id);
        let entry = same.next().ok_or(RecorderError::RecordingChanged)?;
        if same.next().is_some() {
            return Err(invalid("two recordings have the same name"));
        }
        if &entry.recording != recording {
            return Err(RecorderError::RecordingChanged);
        }
        if !entry.is_complete {
            return Err(invalid("the listing has no valid size and times for it"));
        }
        let number = entry
            .number
            .ok_or_else(|| invalid("the recording has no number"))?;
        let shared = self
            .entries
            .iter()
            .filter(|other| other.number == Some(number));
        if shared.count() > 1 {
            return Err(invalid("two recordings have the same number"));
        }
        Ok(number)
    }

    pub(crate) async fn fetch_over_bluetooth(
        &mut self,
        number: u64,
        recording: &Recording,
        partial: &mut Partial,
        operation: &Operation,
    ) -> Result<()> {
        operation.check()?;
        let source = Source::File { number };
        let result = self.packets(source, recording, partial, operation).await;
        match &result {
            Err(RecorderError::Disconnected { .. }) => return result,
            // Let the recorder finish the packet that was asked for. A command that
            // interrupts it, `*APP#filecmd#0#`, makes a recorder lose the link.
            Err(RecorderError::Cancelled) => {
                let parse = |answer: &[u8]| answer.starts_with(b"*DEV#opusfile#").then_some(());
                let _ = self
                    .answer(&operation.wind_down(), PACKET_LIMIT, parse)
                    .await;
            }
            _ => {}
        }
        // The number 0 ends the transfer.
        let ended = self.send(file_request("opusfile", 0, number, 0)).await;
        if self.decoder.incoming().is_some() {
            self.decoder.abandon();
        }
        // A complete file is good, whatever happens to the link afterwards.
        if partial.is_complete() {
            Ok(())
        } else {
            result.and(ended)
        }
    }

    async fn packets(
        &mut self,
        source: Source,
        recording: &Recording,
        partial: &mut Partial,
        operation: &Operation,
    ) -> Result<()> {
        let first = self.packet(operation, source, 1).await?;
        let layout = Layout::new(&first, partial.total());
        let (position, data) = layout.place(&first)?;
        partial.write(position, data)?;
        let mut number = match recording.crc32 {
            // The first packet of the rest can overlap with the partial file.
            Some(_) => layout.packet_at(partial.offset()).max(2),
            None => 2,
        };
        while number <= layout.packets() {
            let packet = self.packet(operation, source, number).await?;
            let (position, data) = layout.place(&packet)?;
            partial.write(position, data)?;
            number += 1;
        }
        Ok(())
    }

    /// Runs after the core listed the recordings, so the file number is fresh.
    pub(crate) async fn delete_file(
        &mut self,
        recording: &Recording,
        operation: &Operation,
    ) -> Result<()> {
        // Nothing is sent yet, so every failure here is a refusal.
        let number = self
            .file_number(recording)
            .map_err(|error| refused(&error.to_string()))?;
        if !is_file_name(&recording.id) {
            return Err(refused("no command can carry the name of the recording"));
        }
        let command = format!("*APP#delfile#{number}#{}#", recording.id);
        let expected = format!("*DEV#delfile#0#{number}#{}#", recording.id);
        self.destroy(operation, &command, Duration::from_secs(3), |answer| {
            (answer == expected.as_bytes()).then_some(true)
        })
        .await
    }

    /// Sends a destructive command once. `parse` returns false for a refusal.
    pub(crate) async fn destroy(
        &mut self,
        operation: &Operation,
        command: &str,
        limit: Duration,
        parse: impl Fn(&[u8]) -> Option<bool>,
    ) -> Result<()> {
        if !self.can_send(command.as_bytes()) {
            return Err(RecorderError::Unsupported {
                reason: "the command is longer than the link allows".into(),
            });
        }
        // An answer that already waits belongs to another command.
        match self
            .answer(operation, Duration::from_millis(1), |_| None::<()>)
            .await
        {
            Ok(_) | Err(RecorderError::InvalidData { .. }) => {}
            Err(RecorderError::Busy) => return Err(RecorderError::Busy),
            // The connection is over, and nothing was sent.
            Err(error) => return Err(error),
        }
        operation.commit()?;
        let answer = match self.send(command).await {
            Ok(()) => self.answer(operation, limit, parse).await,
            Err(error) => Err(error),
        };
        match answer {
            Ok(Some(true)) => Ok(()),
            Ok(Some(false)) => Err(refused("it did not do it")),
            _ => Err(RecorderError::UnknownOutcome),
        }
    }
}

/// Reads the answer to `format`: the status, the capacity, and in some versions
/// three more numbers.
pub(crate) fn format_answer(answer: &[u8]) -> Option<bool> {
    let ([status], rest) = numbers(answer, b"*DEV#fmtret#")?;
    let has_capacity = numbers::<2>(rest, b"").is_some_and(|(_, rest)| {
        rest.is_empty() || numbers::<3>(rest, b"").is_some_and(|(_, rest)| rest.is_empty())
    });
    match status {
        0 => has_capacity.then_some(true),
        _ => (rest.is_empty() || has_capacity).then_some(false),
    }
}

/// Makes a playable file. The core compared the CRC-32 before, if there is one.
pub(crate) fn finish(recording: &Recording, partial: &Path, output: &Path) -> Result<&'static str> {
    let storage = |error: io::Error| RecorderError::Storage {
        reason: error.to_string(),
    };
    let input = File::open(partial).map_err(storage)?;
    let converted =
        File::create(output).and_then(|output| ogg::convert(input, BufWriter::new(output)));
    match converted {
        Ok(()) => Ok("opus"),
        Err(error) if error.kind() == ErrorKind::InvalidData => match recording.crc32 {
            // These are the recorder's bytes, in a format that is not known.
            Some(_) => {
                fs::copy(partial, output).map_err(storage)?;
                Ok("raw")
            }
            None => Err(invalid(&error.to_string())),
        },
        Err(error) => Err(storage(error)),
    }
}
