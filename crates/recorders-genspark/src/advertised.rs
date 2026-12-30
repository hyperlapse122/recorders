use recorders_core::Advertisement;

const NAME: &str = "SecondBrain Note";
/// The oldest protocol whose messages this driver knows.
const OLDEST_PROTOCOL: u8 = 21;
const WIFI: u32 = 1 << 30 | 1 << 22;

/// What the recorder says about itself before a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Advertised {
    /// The hardware address.
    pub(crate) serial: String,
    pub(crate) sku: String,
    pub(crate) protocol: u8,
    pub(crate) abilities: u32,
    pub(crate) registered: bool,
}

impl Advertised {
    pub(crate) fn parse(advertisement: &Advertisement) -> Option<Self> {
        if advertisement.name.as_deref() != Some(NAME) {
            return None;
        }
        // The recorder has no company identifier. The first two characters of its
        // SKU are in that place.
        let mut found = advertisement
            .manufacturer_data
            .iter()
            .filter_map(|section| {
                let mut data = section.company.to_le_bytes().to_vec();
                data.extend_from_slice(&section.data);
                Self::parse_data(&data)
            });
        // Two candidates cannot be told apart.
        let advertised = found.next()?;
        found.next().is_none().then_some(advertised)
    }

    fn parse_data(data: &[u8]) -> Option<Self> {
        if data.get(23..25)? != b"NV"
            || data[20] < OLDEST_PROTOCOL
            || !data[..3].iter().all(|byte| (b' '..=b'~').contains(byte))
        {
            return None;
        }
        let address: Vec<_> = data[3..9]
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect();
        Some(Self {
            serial: address.join(":"),
            sku: String::from_utf8(data[..3].to_vec()).ok()?,
            protocol: data[20],
            abilities: u32::from_be_bytes(data[16..20].try_into().ok()?),
            registered: data[15] & 0x40 != 0,
        })
    }

    pub(crate) fn has_wifi(&self) -> bool {
        self.abilities & WIFI == WIFI
    }

    /// Whether the replies to `unbound` and `default` were seen on this kind.
    pub(crate) fn can_be_reset(&self) -> bool {
        self.sku == "602" && self.protocol == 24
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use recorders_core::ManufacturerData;

    const DATA: &[u8] = b"602\x02\0\0\0\0\x01GSPKHW\x40\xd2\x46\0\0\x18A1NV";

    fn parse(data: &[u8]) -> Option<Advertised> {
        let (company, data) = data.split_first_chunk::<2>()?;
        let section = |company, data: &[u8]| ManufacturerData {
            company,
            data: data.to_vec(),
        };
        Advertised::parse(&Advertisement {
            peripheral: "handle".into(),
            name: Some(NAME.into()),
            manufacturer_data: vec![
                section(42, &[0; 28]),
                section(u16::from_le_bytes(*company), data),
            ],
            rssi: None,
        })
    }

    #[test]
    fn the_company_identifier_is_the_start_of_the_sku() {
        let found = parse(DATA).unwrap();
        assert_eq!(found.sku, "602");
        assert_eq!(found.serial, "02:00:00:00:00:01");
        assert_eq!((found.protocol, found.abilities), (24, 0xd246_0000));
        assert!(found.registered && found.has_wifi() && found.can_be_reset());
    }

    #[test]
    fn short_old_and_foreign_advertisements_are_ignored() {
        for length in 0..DATA.len() {
            assert_eq!(parse(&DATA[..length]), None);
        }
        let changed = |index: usize, value| {
            let mut data = DATA.to_vec();
            data[index] = value;
            parse(&data)
        };
        assert_eq!(changed(20, 20), None);
        assert!(changed(20, 21).is_some());
        assert_eq!(changed(23, 0), None);
        assert_eq!(changed(2, 0), None);
        assert!(!changed(15, 0).unwrap().registered);
        assert!(!changed(17, 0).unwrap().has_wifi());
    }
}
