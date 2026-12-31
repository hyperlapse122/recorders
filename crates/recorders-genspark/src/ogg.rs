use std::io::{self, ErrorKind, Read, Write};

/// The rate that the header names as that of the original sound. It does not
/// affect playback.
const INPUT_RATE: u32 = 32_000;
const CLOCK_HZ: u32 = 48_000;
const MAX_SEGMENTS: usize = 255;
const VENDOR: &[u8] = b"recorders-genspark";

/// The length of an Opus packet on the 48 kHz clock, from its first bytes.
fn samples(packet: &[u8]) -> Option<u32> {
    let toc = *packet.first()?;
    let config = usize::from(toc >> 3);
    let per_frame = match config {
        0..=11 => [480, 960, 1920, 2880][config % 4],
        12..=15 => [480, 960][config % 2],
        _ => [120, 240, 480, 960][config % 4],
    };
    let frames = match toc & 3 {
        0 => 1,
        3 => u32::from(packet.get(1)? & 0x3f),
        _ => 2,
    };
    Some(per_frame * frames).filter(|samples| (1..=5760).contains(samples))
}

/// Puts a stored recording into an Ogg file without encoding it again.
///
/// The recorder stores packets of one 20 ms frame, 40 bytes long in mono and 80
/// in stereo. The width comes from the first packet, because the `frame_size`
/// of the listing can be wrong. Fails with `ErrorKind::InvalidData` when any
/// packet differs from the first one in width, length, or channels.
pub(crate) fn convert(input: impl Read, output: impl Write) -> io::Result<()> {
    let invalid = || {
        io::Error::new(
            ErrorKind::InvalidData,
            "not a sequence of 20 ms Opus packets",
        )
    };
    let mut input = io::BufReader::new(input);
    let toc = *io::BufRead::fill_buf(&mut input)?
        .first()
        .ok_or_else(invalid)?;
    let channels = if toc & 4 == 0 { 1 } else { 2 };
    let mut packet = [0; 80];
    let packet = &mut packet[..usize::from(channels) * 40];
    let mut writer = Writer::new(output, channels, INPUT_RATE, VENDOR)?;
    while !io::BufRead::fill_buf(&mut input)?.is_empty() {
        input
            .read_exact(packet)
            .map_err(|error| match error.kind() {
                ErrorKind::UnexpectedEof => invalid(),
                _ => error,
            })?;
        if packet[0] & 7 != toc & 4 || samples(packet) != Some(960) {
            return Err(invalid());
        }
        writer.append(packet, 960)?;
    }
    writer.finish()
}

/// Writes one Ogg page for each second of audio.
struct Writer<W> {
    output: W,
    sequence: u32,
    granule: u64,
    pending: u32,
    lacing: Vec<u8>,
    body: Vec<u8>,
}

impl<W: Write> Writer<W> {
    fn new(output: W, channels: u8, input_rate: u32, vendor: &[u8]) -> io::Result<Self> {
        let mut writer = Self {
            output,
            sequence: 0,
            granule: 0,
            pending: 0,
            lacing: Vec::new(),
            body: Vec::new(),
        };
        let mut head = [0; 19];
        head[..8].copy_from_slice(b"OpusHead");
        head[8] = 1;
        head[9] = channels;
        head[12..16].copy_from_slice(&input_rate.to_le_bytes());
        writer.append(&head, 0)?;
        writer.page(2)?;

        let mut tags = b"OpusTags".to_vec();
        tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        tags.extend_from_slice(vendor);
        tags.extend_from_slice(&0_u32.to_le_bytes());
        writer.append(&tags, 0)?;
        writer.page(0)?;
        Ok(writer)
    }

    fn append(&mut self, packet: &[u8], samples: u32) -> io::Result<()> {
        let segments = packet.len() / 255 + 1;
        if self.lacing.len() + segments > MAX_SEGMENTS {
            self.page(0)?;
        }
        self.lacing.resize(self.lacing.len() + segments - 1, 255);
        self.lacing.push((packet.len() % 255) as u8);
        self.body.extend_from_slice(packet);
        self.pending += samples;
        if self.pending >= CLOCK_HZ || self.lacing.len() == MAX_SEGMENTS {
            self.page(0)?;
        }
        Ok(())
    }

    /// Writes the last page, which is empty after a whole number of seconds.
    fn finish(mut self) -> io::Result<()> {
        self.page(4)?;
        self.output.flush()
    }

    fn page(&mut self, flags: u8) -> io::Result<()> {
        self.granule += u64::from(self.pending);
        let mut page = b"OggS\0".to_vec();
        page.push(flags);
        page.extend_from_slice(&self.granule.to_le_bytes());
        page.extend_from_slice(&1_u32.to_le_bytes()); // The only stream in the file.
        page.extend_from_slice(&self.sequence.to_le_bytes());
        page.extend_from_slice(&[0; 4]);
        page.push(self.lacing.len() as u8);
        page.append(&mut self.lacing);
        page.append(&mut self.body);
        let checksum = checksum(&page);
        page[22..26].copy_from_slice(&checksum.to_le_bytes());
        self.sequence += 1;
        self.pending = 0;
        self.output.write_all(&page)
    }
}

/// Ogg's CRC-32. It has the usual polynomial, but neither reflection nor inversion.
fn checksum(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut index = 0;
        while index < table.len() {
            let mut crc = (index as u32) << 24;
            let mut bit = 0;
            while bit < 8 {
                crc = (crc << 1) ^ if crc >> 31 == 1 { 0x04c1_1db7 } else { 0 };
                bit += 1;
            }
            table[index] = crc;
            index += 1;
        }
        table
    };
    bytes.iter().fold(0, |crc, byte| {
        (crc << 8) ^ TABLE[usize::from((crc >> 24) as u8 ^ byte)]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The length and SHA-256 of what another implementation, in Swift, made of
    /// the same synthetic packets. FFmpeg decoded its files.
    #[test]
    fn known_packets_become_a_known_file() {
        let mut fixture = &include_bytes!("../tests/fixtures/noise.opuspackets")[..];
        let mut packets = Vec::new();
        while let Some((length, rest)) = fixture.split_first_chunk::<2>() {
            let (packet, rest) = rest.split_at(u16::from_le_bytes(*length).into());
            packets.push(packet);
            fixture = rest;
        }
        assert_eq!(packets.len(), 3201);
        for (range, bytes, sha256) in EXPECTED {
            let mut file = Vec::new();
            let mut writer = Writer::new(&mut file, 1, 16_000, b"Note SDK v1").unwrap();
            for packet in &packets[range] {
                writer.append(packet, samples(packet).unwrap()).unwrap();
            }
            writer.finish().unwrap();
            assert_eq!(file.len(), bytes);
            let hash: String = <sha2::Sha256 as sha2::Digest>::digest(&file)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            assert_eq!(hash, sha256);
        }
    }

    const EXPECTED: [(std::ops::Range<usize>, usize, &str); 5] = [
        (
            0..3201,
            105_427,
            "32cd78ff76896376a863bd4eee59371b1083a2376d5c779d2291d93d2b22f9bf",
        ),
        (
            0..1000,
            33_236,
            "dbfefedb0e9952484f32d4a6a73428d48c4b3498e8af74d4e14574b47eefa2fe",
        ),
        (
            1000..2000,
            32_951,
            "eb6c68cac19d434e14ba36feb19c2a33279dda3790aa74b5bb0a2ed546d0b9f3",
        ),
        (
            2000..3000,
            32_958,
            "1095210f27456587cb4973b80d6021ff73ecad4f921747475823b8cef23dbde3",
        ),
        (
            3000..3201,
            6_669,
            "895d18dfe3c7126e7f37fd213f324bbc8c82e3020eb7037f49effea22546fff0",
        ),
    ];

    #[test]
    fn the_packet_length_counts_the_frames() {
        assert_eq!(samples(&[0xf8]), Some(960));
        assert_eq!(samples(&[0xf9]), Some(1920));
        assert_eq!(samples(&[0xfb, 6]), Some(5760));
        for bad in [&[0xfb, 7][..], &[0xfb, 0], &[0xfb], &[]] {
            assert_eq!(samples(bad), None);
        }
    }

    #[test]
    fn mono_and_stereo_files_keep_the_packets() {
        for (toc, width) in [(0xf8, 40), (0xfc, 80)] {
            let mut packet = vec![7; width];
            packet[0] = toc;
            let raw = packet.repeat(75);
            let mut file = Vec::new();
            convert(&raw[..], &mut file).unwrap();
            // An independent reader, which also checks the page checksums.
            let mut reader = ogg::PacketReader::new(io::Cursor::new(file));
            let head = reader.read_packet_expected().unwrap();
            assert_eq!(usize::from(head.data[9]), width / 40);
            assert!(head.first_in_stream());
            reader.read_packet_expected().unwrap();
            let mut stored = Vec::new();
            let mut last = None;
            while let Some(packet) = reader.read_packet().unwrap() {
                stored.extend_from_slice(&packet.data);
                last = Some((packet.absgp_page(), packet.last_in_stream()));
            }
            assert_eq!(stored, raw);
            assert_eq!(last, Some((75 * 960, true)));
        }
    }

    #[test]
    fn a_packet_that_does_not_fit_is_an_error() {
        let convert = |raw: &[u8]| convert(raw, io::sink()).map_err(|error| error.kind());
        assert_eq!(convert(&[0xf8; 80]), Ok(()));
        assert_eq!(convert(&[]), Err(ErrorKind::InvalidData));
        assert_eq!(convert(&[0xf8; 41]), Err(ErrorKind::InvalidData));
        for toc in [0xfc, 0xf0, 0xf9] {
            let mut raw = [0xf8; 80];
            raw[40] = toc;
            assert_eq!(convert(&raw), Err(ErrorKind::InvalidData), "{toc:x}");
        }
    }
}
