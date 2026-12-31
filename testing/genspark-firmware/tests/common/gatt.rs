//! The ATT server of a simulated SecondBrain Note.

use std::{io, time::Duration};

use genspark_simulator::Note;

const BATTERY: u16 = 3;
const COMMAND: u16 = 6;
const NOTIFY: u16 = 8;
const CONFIGURATION: u16 = 9;
const INFORMATION: u16 = 11;
const LAST: u16 = 0xffff;

/// 06068d?c-6b97-11ef-b864-024?ac120002, with the last byte first.
fn uuid(number: u8, node: u8) -> Vec<u8> {
    let start = [
        0x02,
        0,
        0x12,
        0xac,
        0x40 + node,
        0x02,
        0x64,
        0xb8,
        0xef,
        0x11,
        0x97,
        0x6b,
    ];
    [&start[..], &[number << 4 | 0x0c, 0x8d, 0x06, 0x06]].concat()
}

/// Services: first and last handle, and UUID.
fn services() -> [(u16, u16, Vec<u8>); 2] {
    [(1, 3, vec![0x0f, 0x18]), (4, LAST, uuid(0, 0))]
}

/// Characteristics: declaration, properties, and UUID. The value has the next handle.
fn characteristics() -> [(u16, u8, Vec<u8>); 4] {
    [
        (2, 0x02, vec![0x19, 0x2a]),
        (5, 0x04, uuid(1, 1)),
        (7, 0x10, uuid(2, 2)),
        (10, 0x02, uuid(3, 3)),
    ]
}

pub(crate) struct Gatt {
    pub(crate) note: Note,
    is_subscribed: bool,
}

impl Gatt {
    pub(crate) fn new(note: Note) -> Self {
        Self {
            note,
            is_subscribed: false,
        }
    }

    pub(crate) fn connect(&mut self, now: Duration) {
        self.note.advance(now);
        assert!(self.note.connect());
        self.is_subscribed = false;
    }

    /// Answers one PDU.
    pub(crate) fn handle(&mut self, pdu: &[u8]) -> Option<Vec<u8>> {
        let word = |at: usize| u16::from_le_bytes([pdu[at], pdu[at + 1]]);
        let missing = |first: u16| [&[0x01, pdu[0]][..], &first.to_le_bytes(), &[0x0a]].concat();
        Some(match pdu[0] {
            0x02 => vec![0x03, 0xf7, 0x00],
            // One entry in each answer.
            0x10 => {
                let next = services().into_iter().find(|entry| entry.0 >= word(1));
                next.map_or_else(
                    || missing(word(1)),
                    |(first, last, uuid)| entry(0x11, &[first, last], &[], &uuid),
                )
            }
            0x08 => {
                let range = word(1)..=word(3);
                let mut all = characteristics().into_iter();
                all.find(|entry| range.contains(&entry.0)).map_or_else(
                    || missing(word(1)),
                    |(first, properties, uuid)| {
                        let value = (first + 1).to_le_bytes();
                        let rest = [&[properties][..], &value].concat();
                        entry(0x09, &[first], &rest, &uuid)
                    },
                )
            }
            0x04 => {
                assert!((word(1)..=word(3)).contains(&CONFIGURATION));
                vec![0x05, 1, CONFIGURATION as u8, 0, 0x02, 0x29]
            }
            0x0a => {
                let value = match word(1) {
                    BATTERY => vec![self.note.battery],
                    INFORMATION => self.note.information().into_bytes(),
                    other => return Some(missing(other)),
                };
                [vec![0x0b], value].concat()
            }
            0x12 => {
                assert_eq!((word(1), word(3)), (CONFIGURATION, 1));
                self.is_subscribed = true;
                vec![0x13]
            }
            0x52 => {
                assert_eq!(word(1), COMMAND);
                self.note
                    .write(&pdu[3..], || Err(io::ErrorKind::Unsupported.into()));
                return None;
            }
            other => vec![0x01, other, 0, 0, 0x06],
        })
    }

    /// The next notification that is due.
    pub(crate) fn notification(&mut self) -> Option<Vec<u8>> {
        let value = self.note.next_notification()?;
        assert!(self.is_subscribed);
        Some([&[0x1b][..], &NOTIFY.to_le_bytes(), &value].concat())
    }
}

fn entry(opcode: u8, handles: &[u16], rest: &[u8], uuid: &[u8]) -> Vec<u8> {
    let handles: Vec<_> = handles.iter().flat_map(|word| word.to_le_bytes()).collect();
    let length = handles.len() + rest.len() + uuid.len();
    [&[opcode, length as u8][..], &handles, rest, uuid].concat()
}
