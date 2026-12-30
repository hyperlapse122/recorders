//! The messages between the application and the recorder.
//!
//! A message is `*APP#<name>#<fields>#` or `*DEV#<name>#<fields>#`. Some are
//! followed by bytes whose number is one of the fields.

use recorders_core::{RecorderError, Result};

/// The longest text of a message, without the bytes that follow it.
const MAX_TEXT: usize = 512;
/// The most bytes that may follow a message.
pub(crate) const MAX_PAYLOAD: u64 = 1024 * 1024;
const LEAD: &[u8] = b"*DEV#";

pub(crate) fn invalid(reason: &str) -> RecorderError {
    RecorderError::InvalidData {
        reason: reason.into(),
    }
}

/// What a button press or a recording command does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Stop = 0,
    Start = 1,
    Pause = 2,
    Resume = 3,
}

impl Action {
    fn new(number: u64) -> Option<Self> {
        [Self::Stop, Self::Start, Self::Pause, Self::Resume]
            .get(usize::try_from(number).ok()?)
            .copied()
    }

    pub(crate) fn command(self, quality: u8) -> String {
        format!("*APP#record#{}#{quality}#1#", self as u8)
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Message {
    AppKey {
        accepted: bool,
    },
    Bound {
        accepted: bool,
    },
    /// The recorder's button. The application has to repeat the action as a command.
    Button {
        action: Action,
        quality: u8,
    },
    /// The answer to a recording command, or what the recorder does on its own.
    Record {
        action: Action,
        file: Option<String>,
    },
    /// The file of the last `Record`, which arrived after a pause.
    RecordFile(String),
    Audio(Vec<Vec<u8>>),
    /// An answer about storage or Wi-Fi, for the code that asked.
    Storage(Vec<u8>),
    /// The answer to the last command of the handshake.
    OsType,
    Other,
}

/// Finds the messages in the notifications, which split and merge them.
#[derive(Default)]
pub(crate) struct Decoder {
    buffer: Vec<u8>,
    /// Whether the rest of an abandoned message may still arrive. Everything up
    /// to the next message is dropped.
    skipping: bool,
    /// The recording message that a pause ended. Its last fields may still arrive.
    shortened: Option<Action>,
    received: u64,
}

/// Messages whose fields the driver reads. The recorder also sends others.
const PARSED: [&[u8]; 14] = [
    b"appkey",
    b"bound",
    b"devrec",
    b"record",
    b"stream",
    b"wifi",
    b"mem",
    b"listreq",
    b"flist",
    b"opusfile",
    b"delfile",
    b"fmtret",
    b"unbound",
    b"default",
];

/// The length after `*DEV#<name>#` of a message that is not in `PARSED`. It may
/// have no fields, and `algkey` has 16 arbitrary bytes. Such a message ends at
/// the next one or with its notification.
fn other_length(name: &[u8], rest: &[u8]) -> Option<usize> {
    if name == b"algkey" && rest.get(16) == Some(&b'#') {
        return Some(17);
    }
    rest.windows(LEAD.len())
        .position(|bytes| bytes == LEAD)
        .or_else(|| {
            rest.last()
                .is_none_or(|byte| *byte == b'#')
                .then_some(rest.len())
        })
}

impl Decoder {
    pub(crate) fn push(&mut self, data: &[u8]) -> Result<()> {
        self.received += data.len() as u64;
        if self.buffer.len() + data.len() > 2 * MAX_PAYLOAD as usize {
            self.abandon();
            return Err(invalid("a message is too long"));
        }
        self.buffer.extend_from_slice(data);
        if self.skipping {
            let start = self
                .buffer
                .windows(LEAD.len())
                .position(|bytes| bytes == LEAD);
            self.skipping = start.is_none();
            // The next start may be split too.
            let kept = self.buffer.len().saturating_sub(LEAD.len() - 1);
            self.buffer.drain(..start.unwrap_or(kept));
        }
        Ok(())
    }

    /// Drops the message that is arriving, with what is still to come of it.
    pub(crate) fn abandon(&mut self) {
        self.buffer.clear();
        self.shortened = None;
        self.skipping = true;
    }

    /// The bytes received so far, while a message other than live audio is
    /// incomplete.
    pub(crate) fn incoming(&self) -> Option<u64> {
        let is_answer = !self.buffer.is_empty() && !self.buffer.starts_with(b"*DEV#stream#");
        (self.skipping || is_answer).then_some(self.received)
    }

    /// Whether a pause could complete the message that is arriving.
    pub(crate) fn is_partial(&self) -> bool {
        !self.skipping && !self.buffer.is_empty()
    }

    /// Returns the next complete message.
    ///
    /// Some versions leave out the last fields of a recording message. Only the
    /// next message or a pause, given as `after_gap`, shows that they will not come.
    /// After an error, the decoder skips to the next message.
    pub(crate) fn next(&mut self, after_gap: bool) -> Result<Option<Message>> {
        if self.skipping {
            return Ok(None);
        }
        if let Some(action) = self.shortened
            && let Some(first) = self.buffer.first()
        {
            if first.is_ascii_digit() && self.buffer.len() <= MAX_TEXT {
                let Some((length, file)) = late_file(&self.buffer) else {
                    return Ok(None);
                };
                self.shortened = None;
                self.buffer.drain(..length);
                // The next recording must not get the name of a stopped one.
                let file = file.filter(|_| action != Action::Stop);
                return Ok(Some(file.map_or(Message::Other, Message::RecordFile)));
            }
            self.shortened = None;
        }
        match decode(&self.buffer, after_gap) {
            Ok(Some((length, message))) => {
                self.buffer.drain(..length);
                if after_gap && let Message::Record { action, file: None } = &message {
                    self.shortened = Some(*action);
                }
                Ok(Some(message))
            }
            Ok(None) => Ok(None),
            Err(reason) => {
                self.abandon();
                Err(invalid(reason))
            }
        }
    }
}

/// The last two fields of a recording message, and their length.
fn late_file(data: &[u8]) -> Option<(usize, Option<String>)> {
    let mut ends = data.iter().enumerate().filter(|(_, byte)| **byte == b'#');
    let (number, _) = ends.next()?;
    let (end, _) = ends.next()?;
    let file = std::str::from_utf8(&data[number + 1..end]).ok();
    let file = file.filter(|name| is_file_name(name)).map(str::to_owned);
    Some((end + 1, file))
}

fn decode(
    data: &[u8],
    after_gap: bool,
) -> std::result::Result<Option<(usize, Message)>, &'static str> {
    const BAD_FIELD: &str = "a message has a malformed field";
    if LEAD.starts_with(data) {
        return Ok(None);
    }
    if !data.starts_with(LEAD) {
        return Err("a message has no start");
    }
    let unfinished = || {
        if data.len() <= MAX_TEXT {
            Ok(None)
        } else {
            Err("a message has no end")
        }
    };
    if let Some(end) = data[5..].iter().position(|byte| *byte == b'#') {
        let name = &data[5..5 + end];
        if !PARSED.contains(&name) {
            let message = if name == b"ostype" {
                Message::OsType
            } else {
                Message::Other
            };
            return match other_length(name, &data[6 + end..]) {
                Some(length) => Ok(Some((6 + end + length, message))),
                None => unfinished(),
            };
        }
    }

    let mut fields = Vec::with_capacity(9);
    let mut at = LEAD.len();
    let mut wanted = 2;
    while fields.len() < wanted {
        let Some(length) = data[at..].iter().position(|byte| *byte == b'#') else {
            return unfinished();
        };
        if at + length > MAX_TEXT {
            return Err("a message has no end");
        }
        fields.push(std::str::from_utf8(&data[at..at + length]).map_err(|_| BAD_FIELD)?);
        at += length + 1;
        wanted = match fields[0] {
            "stream" | "bound" | "mem" | "flist" | "unbound" => 3,
            "devrec" | "listreq" | "delfile" => 4,
            "opusfile" => 6,
            "record" => 8,
            "wifi" if fields.get(1) == Some(&"1") => 8,
            "fmtret" if fields.get(1) == Some(&"0") => 4,
            _ => 2,
        };
        // Some versions leave out the file, or the last field of a button press.
        if matches!((fields[0], fields.len()), ("record", 6) | ("devrec", 3))
            && ((after_gap && at == data.len()) || data[at..].starts_with(LEAD))
        {
            break;
        }
    }
    if fields[0] == "fmtret" && fields[1] == "0" && data.get(at).is_some_and(u8::is_ascii_digit) {
        // Three more numbers follow in some versions.
        let marks = data[at..].iter().enumerate();
        let Some((end, _)) = marks.filter(|(_, byte)| **byte == b'#').nth(2) else {
            return Ok(None);
        };
        at += end + 1;
    }

    let number = |index: usize| fields[index].parse::<u64>().map_err(|_| BAD_FIELD);
    let payload = match fields[0] {
        "stream" => number(1)?,
        "listreq" => number(2)?,
        "opusfile" => number(4)?,
        _ => 0,
    };
    if payload > MAX_PAYLOAD {
        return Err("a message announces too many bytes");
    }
    let end = at + payload as usize;
    let Some(body) = data.get(at..end) else {
        return Ok(None);
    };
    let message = match fields[0] {
        "appkey" => Message::AppKey {
            accepted: fields[1] == "0",
        },
        "bound" => Message::Bound {
            accepted: fields[1] == "0" && fields[2] == "1",
        },
        "devrec" => Message::Button {
            action: Action::new(number(1)?).ok_or(BAD_FIELD)?,
            quality: u8::try_from(number(2)?)
                .ok()
                .filter(|quality| *quality <= 2)
                .ok_or(BAD_FIELD)?,
        },
        "record" => {
            number(5)?; // The elapsed milliseconds.
            let file = match fields.get(7) {
                Some(name) if is_file_name(name) && number(6).is_ok() => Some((*name).to_owned()),
                Some(_) => return Err(BAD_FIELD),
                None => None,
            };
            Message::Record {
                action: Action::new(number(1)?).ok_or(BAD_FIELD)?,
                file,
            }
        }
        "stream" => {
            let size = number(2)? as usize;
            if !(1..=1275).contains(&size) || body.is_empty() || body.len() % size != 0 {
                return Err("a message has audio of an impossible length");
            }
            Message::Audio(body.chunks_exact(size).map(<[u8]>::to_vec).collect())
        }
        _ => Message::Storage(data[..end].to_vec()),
    };
    Ok(Some((end, message)))
}

/// Whether a command can carry this file name.
pub(crate) fn is_file_name(name: &str) -> bool {
    (1..=60).contains(&name.len())
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

pub(crate) fn decimal(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

/// Reads `N` numbers after `prefix`, and returns what follows them.
pub(crate) fn numbers<'a, const N: usize>(
    message: &'a [u8],
    prefix: &[u8],
) -> Option<([u64; N], &'a [u8])> {
    let mut rest = message.strip_prefix(prefix)?;
    let mut numbers = [0; N];
    for number in &mut numbers {
        let end = rest.iter().position(|byte| *byte == b'#')?;
        *number = decimal(&rest[..end])?;
        rest = &rest[end + 1..];
    }
    Some((numbers, rest))
}

/// A numbered part of a file or of the listing.
#[derive(Debug, PartialEq)]
pub(crate) struct Packet {
    /// How many packets the whole has.
    pub(crate) total: u64,
    /// The number of this one, from 1.
    pub(crate) number: u64,
    pub(crate) data: Vec<u8>,
    pub(crate) is_intact: bool,
}

impl Packet {
    pub(crate) fn new(total: u64, number: u64, crc: u64, data: &[u8]) -> Self {
        Self {
            total,
            number,
            data: data.to_vec(),
            is_intact: u64::from(crc32fast::hash(data)) == crc,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(parts: &[&[u8]]) -> Vec<Message> {
        let mut decoder = Decoder::default();
        let mut found = Vec::new();
        for part in parts {
            decoder.push(part).unwrap();
            while let Some(message) = decoder.next(false).unwrap() {
                found.push(message);
            }
        }
        found
    }

    fn record(action: Action, file: Option<&str>) -> Message {
        Message::Record {
            action,
            file: file.map(str::to_owned),
        }
    }

    const PRESS: Message = Message::Button {
        action: Action::Start,
        quality: 2,
    };

    #[test]
    fn audio_may_contain_delimiters_and_break_anywhere() {
        let burst = [
            &b"*DEV#stream#80#40#"[..],
            &[b'#'; 40],
            &[0; 40],
            b"*DEV#appkey#0#",
        ]
        .concat();
        for cut in 0..=burst.len() {
            let (start, end) = burst.split_at(cut);
            assert_eq!(
                all(&[start, end]),
                [
                    Message::Audio(vec![vec![b'#'; 40], vec![0; 40]]),
                    Message::AppKey { accepted: true }
                ]
            );
        }
    }

    #[test]
    fn a_malformed_message_does_not_hide_the_next_one() {
        let mut decoder = Decoder::default();
        for bad in [
            &b"*DEV#stream#1048577#1#"[..],
            b"*DEV#stream#1#0#x",
            b"*DEV#stream#2#3#ab",
            b"*DEV#record#4#0#1#1#0#7#test.raw#",
            b"*DEV#record#1#0#1#1#0#7#../test#",
            b"*DEV#devrec#1#3#0#",
            &[b'x'; 600],
        ] {
            decoder.push(bad).unwrap();
            // The bytes before the next start are skipped, not reported again.
            match decoder.next(false) {
                Err(RecorderError::InvalidData { .. }) => {}
                other => assert_eq!(other, Ok(None), "{bad:?}"),
            }
            decoder
                .push(b"*DEV#devrec#1#2#0#*DEV#record#1#0#1084752896#1#0#7#test.raw#")
                .unwrap();
            assert_eq!(decoder.next(false).unwrap(), Some(PRESS));
            assert_eq!(
                decoder.next(false).unwrap(),
                Some(record(Action::Start, Some("test.raw")))
            );
        }
    }

    #[test]
    fn answers_that_nobody_reads_do_not_disturb_the_next_message() {
        // A recorder with protocol 24 answers the handshake this way. The bytes of
        // `algkey` are not UTF-8, and one of them is a delimiter.
        let mut algkey = b"*DEV#algkey#".to_vec();
        algkey.extend([
            0x59, 0x23, 0xf0, 0x3c, 0x94, 0x03, 0xbd, 0x92, 0xec, 0x59, 0x47, 0x80, 0x52, 0xb8,
            0x19, 0xff, b'#',
        ]);
        let button = b"*DEV#devrec#1#2#0#";
        for (other, message) in [
            (&algkey[..], Message::Other),
            (b"*DEV#rtc#0#1735689600#", Message::Other),
            (b"*DEV#version#a#b#", Message::Other),
        ] {
            assert_eq!(all(&[&[other, button].concat()]), [message, PRESS]);
            assert_eq!(all(&[other, button]), [Message::Other, PRESS]);
        }
        assert_eq!(all(&[b"*DEV#ostype#", button]), [Message::OsType, PRESS]);
    }

    #[test]
    fn a_missing_file_name_needs_a_pause_or_the_next_message() {
        let text = b"*DEV#record#2#0#1084752896#1#20#7#test.raw#";
        for cut in 0..text.len() {
            let (start, end) = text.split_at(cut);
            assert_eq!(
                all(&[start, end]),
                [record(Action::Pause, Some("test.raw"))]
            );
        }
        let short = &b"*DEV#record#0#0#1084752896#1#0#"[..];
        let mut decoder = Decoder::default();
        decoder.push(short).unwrap();
        assert_eq!(decoder.next(false).unwrap(), None);
        assert_eq!(
            decoder.next(true).unwrap(),
            Some(record(Action::Stop, None))
        );
        assert_eq!(
            all(&[short, b"*DEV#devrec#1#2#*DEV#appkey#1#"]),
            [
                record(Action::Stop, None),
                PRESS,
                Message::AppKey { accepted: false }
            ]
        );
    }

    #[test]
    fn the_answer_to_a_format_has_two_or_five_numbers() {
        for text in [
            &b"*DEV#fmtret#0#1024#1024#"[..],
            b"*DEV#fmtret#0#1#2#3#4#5#",
            b"*DEV#fmtret#1#",
        ] {
            assert_eq!(all(&[text]), [Message::Storage(text.to_vec())]);
        }
    }
}
