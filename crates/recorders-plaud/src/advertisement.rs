use std::fmt::Write;

use crate::wire::{PROTOCOL, u16_at, u24_at};

/// The Bluetooth company id of the manufacturer data.
pub const COMPANY: u16 = 0x005d;
const SIZE: usize = 23;

/// The manufacturer data of a Note Pro.
#[derive(Clone, PartialEq, Eq)]
pub struct Advertised {
    /// 16 digits. It identifies the recorder to the account service.
    pub serial: String,
    /// 881 or 883.
    pub project: u16,
    /// The firmware build.
    pub firmware: u32,
    /// Whether it belongs to an account.
    pub bound: Option<bool>,
}

impl Advertised {
    /// Reads what follows the company id. Returns `None` for another product
    /// and for a protocol that this crate does not speak.
    pub fn read(data: &[u8]) -> Option<Self> {
        // The project code, the version, and the serial follow their lengths.
        if data.len() != SIZE || data[0] != 2 || data[3..5] != [4, b'V'] || data[8] != 8 {
            return None;
        }
        let project = u16_at(data, 1);
        if !matches!(project, 881 | 883) || u16_at(data, 18) != PROTOCOL {
            return None;
        }
        let mut serial = String::with_capacity(16);
        for byte in &data[9..17] {
            let _ = write!(serial, "{byte:02X}");
        }
        Some(Self {
            serial,
            project,
            firmware: u24_at(data, 5),
            bound: match data[21..] {
                [1, flag @ (0 | 1)] => Some(flag == 1),
                _ => None,
            },
        })
    }

    /// Builds the manufacturer data. Fails when the serial is not 16
    /// hexadecimal digits.
    #[cfg(feature = "_testing")]
    pub fn encode(&self) -> Option<Vec<u8>> {
        let mut data = vec![0; SIZE];
        data[0] = 2;
        data[1..3].copy_from_slice(&self.project.to_le_bytes());
        data[3..5].copy_from_slice(&[4, b'V']);
        data[5..8].copy_from_slice(&self.firmware.to_le_bytes()[..3]);
        data[8] = 8;
        if self.serial.len() != 16 {
            return None;
        }
        for (index, byte) in data[9..17].iter_mut().enumerate() {
            let digits = self.serial.get(index * 2..index * 2 + 2)?;
            *byte = u8::from_str_radix(digits, 16).ok()?;
        }
        data[17] = 0x44;
        data[18..20].copy_from_slice(&PROTOCOL.to_le_bytes());
        data[20] = 4;
        if let Some(bound) = self.bound {
            data[21..].copy_from_slice(&[1, u8::from(bound)]);
        }
        Some(data)
    }
}
