//! Sound for the microphones of the board, read from an Ogg Opus file.
//!
//! The audio processors encode 20 ms of mono sound into 80 bytes. Renode cannot
//! run them, so the file has to hold such packets already.

/// The records of `AudioProcessors.Hear`: a peak level and an Opus packet.
const PACKET: usize = 80;
/// The packets do not say how loud they are. The waveform on the display uses this level.
const LEVEL: i16 = 8000;

pub(crate) fn records(file: &[u8]) -> Result<Vec<u8>, String> {
    let packets = packets(file).ok_or("The sound is not a complete Ogg file.")?;
    let [head, _tags, sound @ ..] = packets.as_slice() else {
        return Err("The sound has no Opus headers.".into());
    };
    if !head.starts_with(b"OpusHead") {
        return Err("The sound is not Opus.".into());
    }
    if head.get(9) != Some(&1) {
        return Err("The sound must have one channel.".into());
    }
    let mut records = Vec::with_capacity(sound.len() * (2 + PACKET));
    for packet in sound {
        if packet.len() != PACKET || packet_milliseconds(packet[0], packet[1]) != Some(20) {
            return Err(
                "The sound must be Opus with a constant bit rate of 32 kbit/s and 20 ms packets."
                    .into(),
            );
        }
        records.extend_from_slice(&LEVEL.to_le_bytes());
        records.extend_from_slice(packet);
    }
    Ok(records)
}

/// The duration of a packet with a single frame (RFC 6716, sections 3.1 and 3.2).
fn packet_milliseconds(contents: u8, count: u8) -> Option<u8> {
    let configuration = contents >> 3;
    // An encoder pads a frame to a constant size with the form that states a frame count.
    if !(contents & 3 == 0 || contents & 3 == 3 && count & 0x3f == 1) {
        return None;
    }
    match configuration {
        0..12 => [10, 20, 40, 60]
            .get(usize::from(configuration & 3))
            .copied(),
        12..16 => Some(if configuration & 1 == 0 { 10 } else { 20 }),
        _ => [0, 5, 10, 20].get(usize::from(configuration & 3)).copied(),
    }
}

/// Joins the segments of each packet (RFC 3533, section 6).
fn packets(mut file: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut packets = Vec::new();
    let mut packet = Vec::new();
    while !file.is_empty() {
        if !file.starts_with(b"OggS\0") {
            return None;
        }
        let count = usize::from(*file.get(26)?);
        let lengths = file.get(27..27 + count)?;
        let mut body = &file[27 + count..];
        for length in lengths {
            let (segment, rest) = body.split_at_checked(usize::from(*length))?;
            packet.extend_from_slice(segment);
            body = rest;
            if *length < 255 {
                packets.push(std::mem::take(&mut packet));
            }
        }
        file = body;
    }
    packet.is_empty().then_some(packets)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(packets: &[&[u8]]) -> Vec<u8> {
        let mut page = b"OggS\0".to_vec();
        page.resize(26, 0);
        let lengths: Vec<u8> = packets
            .iter()
            .flat_map(|packet| {
                let mut lengths = vec![255; packet.len() / 255];
                lengths.push((packet.len() % 255) as u8);
                lengths
            })
            .collect();
        page.push(lengths.len() as u8);
        page.extend(lengths);
        page.extend(packets.concat());
        page
    }

    const HEAD: &[u8] = b"OpusHead\x01\x01";

    #[test]
    fn keeps_every_sound_packet_and_adds_its_level() {
        // The tags are long enough to need several segments.
        let tags = [b'x'; 600];
        let mut packet = [0; PACKET];
        packet[..2].copy_from_slice(&[0x4b, 0x41]);
        let file = [page(&[HEAD]), page(&[&tags, &packet]), page(&[&packet])].concat();
        let records = records(&file).unwrap();
        assert_eq!(records.len(), 2 * (2 + PACKET));
        assert_eq!(records[..2], LEVEL.to_le_bytes());
        assert_eq!(records[2..2 + PACKET], packet);
    }

    #[test]
    fn explains_what_the_board_cannot_play() {
        let error = |file: &[u8]| records(file).unwrap_err();
        assert!(error(b"RIFF").contains("Ogg"));
        assert!(error(&page(&[HEAD])).contains("headers"));
        assert!(error(&page(&[b"vorbis", b""])).contains("not Opus"));
        assert!(error(&page(&[b"OpusHead\x01\x02", b""])).contains("one channel"));
        assert!(error(&page(&[HEAD, b"", &[0x48; 79]])).contains("32 kbit/s"));
        assert!(error(&page(&[HEAD, b"", &[0x4b; PACKET]])).contains("20 ms"));
        let mut cut = page(&[HEAD, b"", &[0x48; PACKET]]);
        cut.pop();
        assert!(error(&cut).contains("complete"));
    }
}
