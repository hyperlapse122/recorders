use recorders_core::{Advertisement, ManufacturerData};

use crate::{
    air::{ADVERTISEMENT, SCAN_RESPONSE},
    link_layer::connect_request,
};

/// The model keeps no signal strength. This is a recorder close by.
const RSSI: i16 = -40;

/// What the firmware said about itself in advertising packets.
#[derive(Default)]
pub(crate) struct Advertiser {
    /// Header and address of the last advertisement.
    seen: Option<(u8, [u8; 6])>,
    name: Option<String>,
    manufacturer: Option<ManufacturerData>,
}

impl Advertiser {
    pub(crate) fn see(&mut self, frame: &[u8]) {
        let [kind @ (ADVERTISEMENT | SCAN_RESPONSE), head, _, rest @ ..] = frame else {
            return;
        };
        let Some((address, mut data)) = rest.split_first_chunk() else {
            return;
        };
        if *kind == ADVERTISEMENT {
            self.seen = Some((*head, *address));
        }
        while let [length, rest @ ..] = data {
            let Some((field, next)) = rest.split_at_checked((*length).into()) else {
                return;
            };
            match field {
                [8 | 9, name @ ..] => {
                    self.name = Some(String::from_utf8_lossy(name).into_owned());
                }
                [0xff, low, high, data @ ..] => {
                    self.manufacturer = Some(ManufacturerData {
                        company: u16::from_le_bytes([*low, *high]),
                        data: data.to_vec(),
                    });
                }
                _ => (),
            }
            data = next;
        }
    }

    /// The Bluetooth address, which is the handle of the peripheral.
    pub(crate) fn address(&self) -> Option<String> {
        let (_, address) = self.seen?;
        let octets: Vec<_> = address.iter().rev().map(|b| format!("{b:02X}")).collect();
        Some(octets.join(":"))
    }

    /// Everything, once the advertisement and the scan response are here.
    pub(crate) fn complete(&self) -> Option<Advertisement> {
        Some(Advertisement {
            peripheral: self.address()?,
            name: Some(self.name.clone()?),
            manufacturer_data: vec![self.manufacturer.clone()?],
            rssi: Some(RSSI),
        })
    }

    pub(crate) fn connect_request(&self) -> Option<Vec<u8>> {
        let (head, address) = self.seen?;
        Some(connect_request(head, address))
    }
}
