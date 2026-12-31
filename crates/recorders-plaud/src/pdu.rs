//! The messages of a Wi-Fi transfer, one in each WebSocket message.
//!
//! | Offset | Type | Meaning |
//! | --- | --- | --- |
//! | 0 | u24 | Size of the whole message |
//! | 3 | u8 | Version |
//! | 4 | u16 | Command |
//! | 6 | u16 | Size of the fields |
//! | 8 | | The fields as JSON, then the data |

use recorders_core::Result;
use serde_json::Value;

use crate::{
    invalid,
    wire::{u16_at, u24_at},
};

/// Something failed. `cmd` names the command, and `code` the reason.
pub const FAILED: u16 = 0;
/// Names the account in `token`, with the time in `stamp`. The answer has a `status`.
pub const HANDSHAKE: u16 = 1;
/// The recorder repeats it until the handshake.
pub const HELLO: u16 = 2;
/// The recorder reports its battery every five seconds.
pub const HEARTBEAT: u16 = 3;
/// Asks for `start` to `end` of the recording `session`. The answer has a `status`.
pub const FETCH: u16 = 12;
/// A part of the recording `session`, from `offset` on.
pub const DATA: u16 = 13;

const HEADER: usize = 8;
/// What the phone sends. The recorder itself sends 2.
const VERSION: u8 = 1;

/// One message.
#[derive(Clone, Debug, PartialEq)]
pub struct Pdu {
    /// What it is about.
    pub command: u16,
    /// A JSON object, or null when there are no fields.
    pub fields: Value,
    /// A part of a recording.
    pub data: Vec<u8>,
}

impl Pdu {
    /// A message without data.
    pub fn new(command: u16, fields: Value) -> Self {
        Self {
            command,
            fields,
            data: Vec::new(),
        }
    }

    /// Reads a message.
    pub fn read(message: &[u8]) -> Result<Self> {
        let parts = || {
            let (header, body) = message.split_at_checked(HEADER)?;
            let is_whole = u24_at(header, 0) as usize == message.len();
            let (fields, data) = body.split_at_checked(u16_at(header, 6).into())?;
            let fields = match fields {
                [] => Value::Null,
                fields => serde_json::from_slice(fields).ok()?,
            };
            is_whole.then(|| Self {
                command: u16_at(header, 4),
                fields,
                data: data.to_vec(),
            })
        };
        parts().ok_or_else(|| invalid("a Wi-Fi message is malformed"))
    }

    /// Builds a message. Fails when it does not fit the format.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let fields = match &self.fields {
            Value::Null => String::new(),
            fields => fields.to_string(),
        };
        let size = HEADER + fields.len() + self.data.len();
        let sizes = u16::try_from(fields.len()).ok().zip(
            u32::try_from(size)
                .ok()
                .filter(|size| *size < 1 << 24)
                .map(u32::to_le_bytes),
        );
        let (fields_size, [a, b, c, _]) =
            sizes.ok_or_else(|| invalid("a Wi-Fi message is too long"))?;
        let mut message = vec![a, b, c, VERSION];
        message.extend(self.command.to_le_bytes());
        message.extend(fields_size.to_le_bytes());
        message.extend(fields.as_bytes());
        message.extend(&self.data);
        Ok(message)
    }

    /// A numeric field.
    pub fn number(&self, name: &str) -> Option<u32> {
        self.fields.get(name)?.as_u64()?.try_into().ok()
    }
}
