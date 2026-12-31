//! Checks Ogg Opus files page by page, and writes small ones.

use recorders_core::{RecorderError, Result};

use crate::{invalid, wire::u32_at};

const PAGE_HEADER: usize = 27;
const CRC: std::ops::Range<usize> = 22..26;
const CONTINUED: u8 = 1;
const FIRST: u8 = 2;
const LAST: u8 = 4;
/// What fits on one page. The longest packet that Opus allows is shorter.
const MAX_PACKET: usize = 65_024;
/// As in the files of a Note Pro.
const PACKETS_PER_PAGE: usize = 18;
/// 20 ms on the 48 kHz clock of Opus.
const PACKET_SAMPLES: u64 = 960;

const fn crc_table() -> [u32; 256] {
    let mut table = [0; 256];
    let mut index = 0;
    while index < table.len() {
        let mut value = (index as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            value = (value << 1) ^ if value >> 31 == 0 { 0 } else { 0x04c1_1db7 };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

/// The CRC of a page, whose own CRC field counts as zero.
fn page_crc(page: &[u8]) -> u32 {
    const TABLE: [u32; 256] = crc_table();
    page.iter().enumerate().fold(0, |crc, (index, &byte)| {
        let byte = if CRC.contains(&index) { 0 } else { byte };
        (crc << 8) ^ TABLE[usize::from((crc >> 24) as u8 ^ byte)]
    })
}

fn damaged(what: &str, offset: usize) -> RecorderError {
    invalid(format!("the audio has {what} at byte {offset}"))
}

struct Page<'a> {
    bytes: &'a [u8],
    lacing: &'a [u8],
    payload: &'a [u8],
    serial: u32,
    flags: u8,
    /// The samples up to the last packet that ends on this page, if any does.
    position: Option<u64>,
}

impl<'a> Page<'a> {
    /// The size of the page that `input` starts with, or `None` when `input`
    /// is too short to tell. `offset` is only for the error.
    fn size(input: &[u8], offset: usize) -> Result<Option<usize>> {
        let magic = b"OggS\0";
        let known = input.len().min(magic.len());
        if input[..known] != magic[..known]
            || input
                .get(5)
                .is_some_and(|flags| flags & !(CONTINUED | FIRST | LAST) != 0)
        {
            return Err(damaged("an invalid page", offset));
        }
        let lacing = input
            .get(26)
            .and_then(|&count| input.get(PAGE_HEADER..PAGE_HEADER + usize::from(count)));
        Ok(lacing.map(|lacing| {
            let payload: usize = lacing.iter().map(|&size| usize::from(size)).sum();
            PAGE_HEADER + lacing.len() + payload
        }))
    }

    /// Reads the page that `input` starts with, or `None` when it is not
    /// complete.
    fn read(input: &'a [u8], offset: usize) -> Result<Option<Self>> {
        let size = Self::size(input, offset)?;
        let Some(bytes) = size.and_then(|size| input.get(..size)) else {
            return Ok(None);
        };
        if u32_at(bytes, CRC.start) != page_crc(bytes) {
            return Err(damaged("a wrong page checksum", offset));
        }
        let (lacing, payload) = bytes[PAGE_HEADER..].split_at(usize::from(bytes[26]));
        let position = u64::from(u32_at(bytes, 6)) | u64::from(u32_at(bytes, 10)) << 32;
        Ok(Some(Self {
            bytes,
            lacing,
            payload,
            serial: u32_at(bytes, 14),
            flags: bytes[5],
            position: (position != u64::MAX).then_some(position),
        }))
    }
}

fn valid_head(packet: &[u8]) -> bool {
    if !packet.starts_with(b"OpusHead")
        || packet.len() < 19
        || !(1..=15).contains(&packet[8])
        || packet[9] == 0
    {
        return false;
    }
    let channels = usize::from(packet[9]);
    if packet[18] == 0 {
        return channels <= 2;
    }
    let Some(mapping) = packet.get(21..21 + channels) else {
        return false;
    };
    let streams = u16::from(packet[19]) + u16::from(packet[20]);
    packet[19] > 0
        && packet[20] <= packet[19]
        && streams <= 255
        && mapping
            .iter()
            .all(|&index| index == 255 || u16::from(index) < streams)
}

fn valid_tags(packet: &[u8]) -> bool {
    /// Skips a length and that many bytes.
    fn skip(rest: &mut &[u8]) -> Option<()> {
        let length = u32_at(rest.get(..4)?, 0) as usize;
        *rest = rest.get(4..)?.get(length..)?;
        Some(())
    }
    let read = || {
        let mut rest = packet.strip_prefix(b"OpusTags")?;
        skip(&mut rest)?;
        let count = u32_at(rest.get(..4)?, 0) as usize;
        rest = &rest[4..];
        // Fails at the end of the packet when the count is wrong.
        (0..count).try_for_each(|_| skip(&mut rest))
    };
    read().is_some()
}

/// Joins the packets of one Opus stream and checks its headers.
#[derive(Default)]
struct Packets {
    count: usize,
    pending: Vec<u8>,
}

impl Packets {
    /// Passes each audio packet that ends on this page to `take`.
    fn accept(&mut self, page: &Page<'_>, mut take: impl FnMut(&[u8])) -> Result<()> {
        let broken = || invalid("the audio has a damaged Opus stream");
        if (page.flags & CONTINUED != 0) == self.pending.is_empty() {
            return Err(broken());
        }
        let mut rest = page.payload;
        for &size in page.lacing {
            let (part, left) = rest.split_at(usize::from(size));
            rest = left;
            self.pending.extend_from_slice(part);
            if self.pending.len() > MAX_PACKET {
                return Err(broken());
            }
            if size == 255 {
                continue;
            }
            let valid = match self.count {
                0 => valid_head(&self.pending),
                1 => valid_tags(&self.pending),
                _ => !self.pending.is_empty(),
            };
            if !valid {
                return Err(broken());
            }
            if self.count >= 2 {
                take(&self.pending);
            }
            self.pending.clear();
            self.count += 1;
        }
        Ok(())
    }
}

/// Checks every page of a complete file and returns its first Opus stream.
///
/// A recording can have a second stream, which some Android decoders cannot
/// play. Page numbers can have gaps after a pause.
pub(crate) fn playable(file: &[u8]) -> Result<Vec<u8>> {
    let mut packets = Packets::default();
    let mut serial = None;
    let mut position = 0;
    let mut audio = Vec::with_capacity(file.len());
    let mut offset = 0;
    while offset < file.len() {
        let page = Page::read(&file[offset..], offset)?
            .ok_or_else(|| damaged("an incomplete page", offset))?;
        offset += page.bytes.len();
        if serial.is_none() && page.flags & FIRST != 0 && page.payload.starts_with(b"OpusHead") {
            serial = Some(page.serial);
        }
        if serial == Some(page.serial) {
            packets.accept(&page, |_| {})?;
            audio.extend_from_slice(page.bytes);
            position = position.max(page.position.unwrap_or(0));
        }
    }
    if packets.count <= 2 || !packets.pending.is_empty() || position == 0 {
        return Err(invalid("the recording has no complete audio"));
    }
    Ok(audio)
}

/// Splits a growing Ogg Opus file into playable pieces.
#[derive(Default)]
pub(crate) struct LiveOgg {
    page: Vec<u8>,
    offset: usize,
    serial: Option<u32>,
    packets: Packets,
}

impl LiveOgg {
    /// Appends one Ogg Opus file for each page with audio that `data` completes.
    pub(crate) fn push(&mut self, data: &[u8], batches: &mut Vec<Vec<u8>>) -> Result<()> {
        self.page.extend_from_slice(data);
        let mut start = 0;
        while let Some(page) = Page::read(&self.page[start..], self.offset)? {
            if *self.serial.get_or_insert(page.serial) == page.serial {
                let mut audio = Vec::new();
                self.packets
                    .accept(&page, |packet| audio.push(packet.to_vec()))?;
                if !audio.is_empty() {
                    batches.push(encode(&audio));
                }
            }
            start += page.bytes.len();
            self.offset += page.bytes.len();
        }
        self.page.drain(..start);
        Ok(())
    }
}

/// Writes one mono Ogg stream.
#[derive(Default)]
struct Writer {
    file: Vec<u8>,
    pages: u32,
}

impl Writer {
    fn page(&mut self, packets: &[impl AsRef<[u8]>], flags: u8, position: u64) {
        let start = self.file.len();
        let lacing: Vec<u8> = packets
            .iter()
            .flat_map(|packet| {
                let size = packet.as_ref().len();
                std::iter::repeat_n(255, size / 255).chain([(size % 255) as u8])
            })
            .collect();
        self.file.extend_from_slice(b"OggS\0");
        self.file.push(flags);
        self.file.extend_from_slice(&position.to_le_bytes());
        self.file.extend_from_slice(&1u32.to_le_bytes());
        self.file.extend_from_slice(&self.pages.to_le_bytes());
        self.file.extend_from_slice(&[0; 4]);
        self.file.push(lacing.len() as u8);
        self.file.extend_from_slice(&lacing);
        for packet in packets {
            self.file.extend_from_slice(packet.as_ref());
        }
        let crc = page_crc(&self.file[start..]);
        self.file[start + CRC.start..start + CRC.end].copy_from_slice(&crc.to_le_bytes());
        self.pages += 1;
    }
}

/// Wraps mono Opus packets of 20 ms, each at most 65,024 bytes long.
pub fn encode(packets: &[impl AsRef<[u8]>]) -> Vec<u8> {
    let mut writer = Writer::default();
    let mut head = *b"OpusHead\x01\x01\0\0\0\0\0\0\0\0\0";
    head[12..16].copy_from_slice(&16_000u32.to_le_bytes());
    writer.page(&[head], FIRST, 0);
    writer.page(&[b"OpusTags\x09\0\0\0recorders\0\0\0\0"], 0, 0);
    let mut start = 0;
    while start < packets.len() {
        let mut lacing = 0;
        let count = packets[start..]
            .iter()
            .take(PACKETS_PER_PAGE)
            .take_while(|packet| {
                lacing += packet.as_ref().len() / 255 + 1;
                lacing <= 255
            })
            .count()
            .max(1);
        let end = (start + count).min(packets.len());
        let flags = if end == packets.len() { LAST } else { 0 };
        writer.page(&packets[start..end], flags, end as u64 * PACKET_SAMPLES);
        start = end;
    }
    writer.file
}

/// Mono Opus silence with 50 packets of 20 ms on each full page.
#[cfg(feature = "_testing")]
pub fn silence(packets: usize) -> Vec<u8> {
    // Code 3 with one frame and 25 bytes of padding, 30 bytes in total.
    let mut packet = [0; 30];
    packet[..5].copy_from_slice(&[0xfb, 0x41, 25, 0xff, 0xfe]);
    encode(&vec![packet; packets.max(1)])
}
