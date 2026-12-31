//! What a central answers below ATT: link-layer control packets and L2CAP signaling.

/// Kinds of a data packet, the LLID field of its header.
pub(crate) const CONTINUATION: u8 = 1;
pub(crate) const START: u8 = 2;
pub(crate) const CONTROL: u8 = 3;

pub(crate) const TERMINATE: u8 = 0x02;

/// Payload octets of a data packet before and after the length update.
/// Bluetooth 5.4, Vol 6, Part B, 4.5.10.
pub(crate) const DEFAULT_OCTETS: usize = 27;
const OCTETS: u16 = 251;

pub(crate) const ATT: u16 = 4;
const SIGNALING: u16 = 5;
const SECURITY: u16 = 6;

/// A connection interval of 15 ms and a supervision timeout of 5 s.
const INTERVAL: u16 = 12;
const SUPERVISION: u16 = 500;

/// A CONNECT_IND from a fixed random address to the advertiser with this
/// packet header and address. Bluetooth 5.4, Vol 6, Part B, 2.3.3.1.
pub(crate) fn connect_request(head: u8, address: [u8; 6]) -> Vec<u8> {
    // The address type of the advertiser moves from TxAdd to RxAdd.
    let mut packet = vec![0x45 | (head & 0x40) << 1, 34];
    packet.extend([0x01, 0, 0, 0, 0, 0xc0]);
    packet.extend(address);
    packet.extend([0xd6, 0x5b, 0x29, 0x71]); // access address
    packet.extend([0x15, 0x3a, 0x7c]); // CRC start value
    packet.push(2); // window of 2.5 ms
    packet.extend([0, 0]);
    packet.extend(INTERVAL.to_le_bytes());
    packet.extend([0, 0]); // latency
    packet.extend(SUPERVISION.to_le_bytes());
    packet.extend([0xff, 0xff, 0xff, 0xff, 0x1f]); // all channels
    packet.push(5); // hop
    packet
}

/// An L2CAP message, once all its fragments are here.
pub(crate) fn whole(message: &[u8]) -> Option<(u16, &[u8])> {
    let [l0, l1, c0, c1, payload @ ..] = message else {
        return None;
    };
    let length = usize::from(u16::from_le_bytes([*l0, *l1]));
    (payload.len() == length).then_some((u16::from_le_bytes([*c0, *c1]), payload))
}

/// The answer to a link-layer control packet. Bluetooth 5.4, Vol 6, Part B, 2.4.2.
pub(crate) fn control(pdu: &[u8], octets: &mut usize) -> Option<Vec<u8>> {
    Some(match pdu {
        // LL_VERSION_IND, sent in reply because this side does not ask first.
        [0x0c, ..] => vec![0x0c, 0x0c, 0xff, 0xff, 0, 0],
        // LL_PERIPHERAL_FEATURE_REQ. This side has data length extension and nothing else.
        [0x0e, ..] => vec![0x09, 0x20, 0, 0, 0, 0, 0, 0, 0],
        [0x0f, ..] => vec![0x11, 0x0f, 0x3b], // LL_CONNECTION_PARAM_REQ: unacceptable values
        [0x12] => vec![0x13],                 // LL_PING_REQ
        // LL_LENGTH_REQ
        [0x14, theirs @ ..] => {
            let theirs = u16::from_le_bytes(*theirs.first_chunk()?);
            *octets = usize::from(theirs.min(OCTETS)).max(DEFAULT_OCTETS);
            let size = OCTETS.to_le_bytes();
            let time = 2120u16.to_le_bytes();
            [&[0x15][..], &size, &time, &size, &time].concat()
        }
        [0x16, ..] => vec![0x18, 0, 0, 0, 0], // LL_PHY_REQ: stay on this PHY
        // Answers and rejections need no answer.
        [0x07 | 0x09 | 0x0d | 0x11 | 0x13 | 0x15, ..] | [] => return None,
        [other, ..] => vec![0x07, *other],
    })
}

/// The other two fixed channels: parameter updates and pairing. This side accepts neither.
pub(crate) fn signal(channel: u16, payload: &[u8]) -> Option<Vec<u8>> {
    match (channel, payload) {
        (SIGNALING, [0x12, id, ..]) => Some(vec![0x13, *id, 2, 0, 1, 0]),
        (SECURITY, [0x0b, ..]) => Some(vec![0x05, 0x05]), // pairing not supported
        _ => None,
    }
}
