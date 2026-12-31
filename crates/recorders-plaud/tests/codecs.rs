//! Fixed byte sequences of the protocol and of the recording file, so that a
//! mistake cannot hide in both the driver and the simulator.

#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

use plaud_simulator::key_pair;
use recorders_core::{RecorderError, Result};
use recorders_plaud::testing::{
    Advertised, Cipher, HEADER, KEYS, KeyPacket, LiveDecoder, Seal, Secrets, Stream, decode,
    encode,
    pdu::{self, Pdu},
    silence,
    wire::{self, Changed, FilePacket, Hello},
};
use rsa::PrivateKey;

#[track_caller]
fn hex(text: &str) -> Vec<u8> {
    let digits = text.as_bytes().chunks(2);
    digits
        .map(|pair| u8::from_str_radix(str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

#[test]
fn an_advertisement_has_the_serial_the_firmware_and_the_owner() {
    let bound = hex("0271030456010801088810000000000001441400040101");
    let read = Advertised::read(&bound).unwrap();
    assert_eq!(read.serial, "8810000000000001");
    assert_eq!((read.project, read.firmware), (881, 67_585));
    assert_eq!(read.bound, Some(true));
    assert_eq!(read.encode().unwrap(), bound);

    let unbound = hex("0273030456010801088810000000000001441400040100");
    let read = Advertised::read(&unbound).unwrap();
    assert_eq!((read.project, read.bound), (883, Some(false)));
    assert_eq!(read.encode().unwrap(), unbound);
}

#[test]
fn an_advertisement_of_something_else_is_ignored() {
    let valid = hex("0271030456010801088810000000000001441400040101");
    let changed = |index: usize, value| {
        let mut data = valid.clone();
        data[index] = value;
        Advertised::read(&data)
    };
    assert!(changed(22, 9).unwrap().bound.is_none(), "unknown flag");
    assert!(changed(21, 0).unwrap().bound.is_none(), "invalid flag");
    for (index, what) in [
        (0, "layout"),
        (1, "product"),
        (4, "letter"),
        (18, "protocol"),
    ] {
        assert!(changed(index, 0x15).is_none(), "{what}");
    }
    assert!(Advertised::read(&valid[..22]).is_none());
    assert!(Advertised::read(&[&*valid, &[0]].concat()).is_none());
}

#[test]
fn requests_have_the_known_bytes() {
    let zeros = "30".repeat(30);
    assert_eq!(
        wire::hello("ab").to_vec(),
        hex(&format!("0200006162{zeros}"))
    );
    assert_eq!(wire::hello("é😀").to_vec()[3..6], *b"??0");
    assert_eq!(wire::set_time(1, -210).to_vec(), hex("01000000fde2"));
    assert_eq!(wire::read_setting(27).to_vec(), hex("011b00"));
    assert_eq!(wire::write_setting(32, 2).to_vec(), hex("02200002000000"));
    assert_eq!(
        wire::pause_or_resume(0x0102_0304).to_vec(),
        hex("0403020100")
    );
    assert_eq!(
        wire::fetch(1, 2, 3).to_vec(),
        hex("010000000200000003000000")
    );
    assert_eq!(
        wire::open_wifi(b"abcd1234").to_vec(),
        hex("006162636431323334")
    );
    let name = format!("eab080{}", "00".repeat(29));
    assert_eq!(wire::set_name("가").to_vec(), hex(&name));
}

#[test]
fn replies_have_the_known_fields() {
    let hello = wire::HELLO.parse(&hex("010100001400fbe20101000156010801"));
    assert_eq!(
        hello.unwrap(),
        Hello {
            status: 0,
            protocol: 20,
            utc_offset_minutes: -330,
            firmware: 67_585
        }
    );
    let state = wire::STATE.parse(&hex("010300000000000000000000d2496b01"));
    let state = state.unwrap();
    assert_eq!((state.active, state.has_find_my), (1_800_000_000, true));
    let paused = wire::PAUSE.parse(&hex("01150000d2496b001600000001"));
    let expected = Changed {
        id: 1_800_000_000,
        bytes: 5632,
        status: 0,
    };
    assert_eq!(paused.unwrap(), expected);
    let stopped = wire::STOP.parse(&hex("01170000d2496b020100220000"));
    assert_eq!(stopped.unwrap(), (1_800_000_000, 8704));
    let page = wire::LIST.parse(&hex("011a00010000000100000000d2496b00f80e000100"));
    let page = page.unwrap();
    assert_eq!((page.request, page.total, page.index), (1, 1, 0));
    assert_eq!(page.entries, [(1_800_000_000, 980_992)]);
    let storage = hex("0106000000c48f0e000000ffffffffffff1f00");
    let (free, total) = wire::STORAGE.parse(&storage).unwrap();
    assert_eq!((free, total), (62_541_529_088, (1 << 53) - 1));
}

#[test]
fn a_short_reply_is_an_error() {
    // Recorders with a shorter reply would otherwise look idle and empty.
    assert!(wire::BATTERY.parse(&hex("010900")).is_err());
    assert!(
        wire::STATE
            .parse(&hex("010300000000000000000000000000"))
            .is_err()
    );
    assert!(wire::STOP.parse(&hex("01170000d2496b00")).is_err());
}

#[test]
fn a_name_can_end_inside_a_character() {
    let frame = |name: &str| [&hex("016c00"), name.as_bytes()].concat();
    let mut name = frame("aé가😀");
    assert_eq!(wire::NAME.parse(&name).unwrap(), "aé가😀");
    name.pop();
    assert_eq!(wire::NAME.parse(&name).unwrap(), "aé가");
    assert_eq!(wire::NAME.parse(&frame("a\0b")).unwrap(), "a");
}

#[test]
fn only_some_events_want_an_answer() {
    let answer = |event| wire::answer(&hex(event));
    assert_eq!(answer("018a00ff010000"), Some(hex("018a00ff08")));
    assert_eq!(
        answer("01130003000c0001000000"),
        Some(hex("01130003000c00"))
    );
    assert_eq!(answer("01130003000c0000000000"), None);
    assert_eq!(answer("01130003000c00"), None);
}

#[test]
fn file_packets_have_the_known_bytes() {
    let data = FilePacket::Data {
        id: 7,
        offset: 208,
        data: vec![1, 2, 3],
    };
    let packets = [
        (data, "0207000000d000000003010203"),
        (FilePacket::End { complete: true }, "0200000000ffffffff0101"),
        (
            FilePacket::End { complete: false },
            "0200000000ffffffff0102",
        ),
        (FilePacket::Done { id: 7 }, "011d0007000000"),
    ];
    for (packet, bytes) in packets {
        let bytes = hex(bytes);
        for end in 0..bytes.len() {
            assert_eq!(FilePacket::read(&bytes[..end]), None);
        }
        assert!(packet.encode().starts_with(&bytes));
        assert_eq!(FilePacket::read(&bytes), Some(packet));
    }
}

#[test]
fn key_packets_can_arrive_in_any_order() {
    let data: Vec<u8> = (0..=255).collect();
    let mut packets = KeyPacket::split(KEYS, &data).unwrap();
    let sizes: Vec<_> = packets.iter().map(Vec::len).collect();
    assert_eq!(sizes, [104, 104, 60]);
    assert_eq!(packets[1][..4], hex("12fe0301"));
    packets.reverse();
    assert_eq!(KeyPacket::join(&packets).unwrap(), data);
    assert!(KeyPacket::join(&packets[1..]).is_err());
    let twice = [&packets[..2], &packets[..1]].concat();
    assert!(KeyPacket::join(&twice).is_err());
}

fn secrets() -> Secrets {
    let mut secrets = [0xa0; 56];
    secrets[32..44].fill(0xa1);
    secrets[44..].fill(0xa2);
    Secrets::new(secrets)
}

#[test]
fn a_session_encrypts_the_known_frame() {
    let envelope = secrets().envelope().unwrap();
    assert_eq!(
        envelope[56..],
        hex("fbe05873e2e9dbca0692b2701cdf4b2242fb2eb4277256ab")
    );

    let packet = hex("a9ac1926a7ce9a8360d496165459f65eca3de6b00acbc77672");
    let frame = hex("0109000052");
    let mut cipher = Cipher::new(secrets());
    assert_eq!(cipher.seal(&frame).unwrap(), packet);
    let mut damaged = packet.clone();
    damaged[12] ^= 1;
    assert_eq!(cipher.open(&damaged), None);
    assert_eq!(cipher.open(&packet), Some(frame.clone()));
    assert_eq!(cipher.open(&packet), None, "a repeated packet");
    let next = Cipher::new(secrets()).seal(&frame).unwrap();
    assert_eq!(cipher.open(&next), None, "an old number");
}

/// The packets come from another implementation of AES-256-GCM.
#[test]
fn a_wifi_connection_encrypts_the_known_messages() {
    let session = Cipher::new(secrets());
    let mut wifi = session.for_wifi();
    // The recorder counts from 1, and the driver from 2.
    let answer =
        hex("33ef885fbe5f113bdf2d221791672d15626284a479a7bc3b1100edd7450bd4a02b9a657af6ce4f09");
    let mut damaged = answer.clone();
    damaged[12] ^= 1;
    assert_eq!(wifi.open(&damaged), None);
    let message = Pdu::read(&wifi.open(&answer).unwrap()).unwrap();
    assert_eq!(message.command, pdu::HANDSHAKE);
    assert_eq!(message.number("status"), Some(0));
    assert_eq!(wifi.open(&answer), None, "a repeated packet");

    let alive = Pdu::new(pdu::HEARTBEAT, serde_json::Value::Null);
    let packet = hex("30ef885fa25f1138dd2d2e17597a0a325f2c550dd13d64e0c5bcafa3");
    assert_eq!(wifi.seal(&alive.encode().unwrap()).unwrap(), packet);
    assert_eq!(
        session.for_wifi().seal(&hex("0800000103000000")).unwrap(),
        packet
    );
}

#[test]
fn wifi_messages_have_the_known_bytes() {
    let data = hex(
        "3a0000020d002f007b2273657373696f6e223a372c226f6666736574223a383632342c226c656e677468223a33\
         2c226c617374223a317d010203",
    );
    let part = Pdu::read(&data).unwrap();
    assert_eq!((part.command, &*part.data), (pdu::DATA, &[1, 2, 3][..]));
    let fields = ["session", "offset", "length", "last"].map(|name| part.number(name));
    assert_eq!(fields, [Some(7), Some(8624), Some(3), Some(1)]);
    for end in 0..data.len() {
        assert!(Pdu::read(&data[..end]).is_err());
    }
    assert!(Pdu::read(&[&*data, &[0]].concat()).is_err());

    let fields = serde_json::json!({ "end": 9, "scene": 1, "session": 7, "start": 2 });
    let fetch = Pdu::new(pdu::FETCH, fields).encode().unwrap();
    let header = hex("310000010c002900");
    let text = br#"{"end":9,"scene":1,"session":7,"start":2}"#;
    assert_eq!(fetch, [&*header, text].concat());
}

#[test]
fn the_audio_cipher_restarts_at_each_segment() {
    let key = std::array::from_fn(|index| index as u8);
    let nonce = std::array::from_fn(|index| 0xa0 + index as u8);
    let start = "2285f6110cf82067442f887d3574935bf05f396b2e00f34cd59f29544eca1a434a1c2aba7aba7f\
                 42a18c5a5d09699fda8c3c5ee0abf63e174d22154037289d7cab33fa7efee8";
    let whole = "3ce7e2982dd64baef979dab6ba5c682fd8ab9071987a5f86a4a51120fcae94393db2375464beaf\
                 91e3830cf015cdc6d7188d90d557fc28947f29453e4d3826c366d0f5a8173f";
    let segments = "c87300fb16d61e4d5e39fe075f6abd61da492f81d4eeed66efa93f4e24b47459602a1c906054\
                    81a8bb9a6c672377f1a0e62a48ca91d820fdb7d4035a1d16b366c1458c14e4c6";
    for (segment, rest) in [(0, whole), (70, segments)] {
        let mut data = hex(&format!("{start}{rest}"));
        let mut stream = Stream::new(&key, &nonce, 4, segment);
        let (first, second) = data.split_at_mut(33);
        stream.apply(first).unwrap();
        stream.apply(second).unwrap();
        let expected: Vec<u8> = (0..140).map(|index| (index * 7) as u8).collect();
        assert_eq!(data, expected, "segment {segment}");
    }
}

fn owner() -> PrivateKey {
    key_pair(0)
}

fn sealed(audio: &[u8], segments: (u32, u32)) -> Vec<u8> {
    let public = owner().to_public_key();
    let seal = Seal::new("simulated-account", &public, [1; 32], [2; 12], segments);
    seal.unwrap().seal(audio).unwrap()
}

fn is_damaged<T>(result: &Result<T>) -> bool {
    matches!(result, Err(RecorderError::InvalidData { .. }))
}

#[test]
fn a_recording_opens_only_with_the_owners_key() {
    let audio = silence(120);
    let file = sealed(&audio, (0, 0));
    assert_eq!(decode(file.clone(), &owner()).unwrap(), audio);
    assert_eq!(decode(sealed(&audio, (4, 777)), &owner()).unwrap(), audio);
    assert_eq!(
        decode(audio.clone(), &owner()).unwrap(),
        audio,
        "not encrypted"
    );
    // RSA hides a failure behind a random key, which has the right length once
    // in 245 times. The audio is damaged then.
    let stranger = key_pair(1);
    let mut errors = (0..5).map(|_| decode(sealed(&audio, (0, 0)), &stranger).unwrap_err());
    assert!(errors.any(|error| error == RecorderError::Unauthorized));
}

#[test]
fn every_damaged_byte_of_a_recording_is_noticed() {
    let file = sealed(&silence(60), (0, 0));
    // The first 12 bytes before the checksum are the format, not data.
    let bytes = [0, 10, 12, 16, 0x84, 0x100, HEADER - 1, HEADER, HEADER + 5]
        .into_iter()
        .chain((HEADER..file.len()).step_by(97));
    for index in bytes {
        let mut damaged = file.clone();
        damaged[index] ^= 0x10;
        assert!(is_damaged(&decode(damaged, &owner())), "byte {index}");
    }
    for end in [0, 7, 511, HEADER, HEADER + 40, file.len() - 1] {
        assert!(is_damaged(&decode(file[..end].to_vec(), &owner())), "{end}");
    }
}

/// The sizes of the pages.
fn pages(mut audio: &[u8]) -> Vec<Vec<u8>> {
    let mut pages = Vec::new();
    while let Some(&count) = audio.get(26) {
        let lacing = &audio[27..27 + usize::from(count)];
        let payload: usize = lacing.iter().map(|&size| usize::from(size)).sum();
        let (page, rest) = audio.split_at(27 + lacing.len() + payload);
        pages.push(page.to_vec());
        audio = rest;
    }
    pages
}

/// Rewrites the checksum with an independent bitwise implementation.
fn with_checksum(mut page: Vec<u8>) -> Vec<u8> {
    page[22..26].fill(0);
    let mut crc = 0u32;
    for &byte in &page {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc >> 31 == 1 { 0x04c1_1db7 } else { 0 };
        }
    }
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

#[test]
fn only_the_audio_stream_is_kept_and_page_numbers_can_have_gaps() {
    let mut own = pages(&silence(120));
    // After a pause, the page numbers go on somewhere else.
    own[3][18] = 90;
    own[3] = with_checksum(own[3].clone());
    let other = pages(&silence(1)).into_iter().map(|mut page| {
        page[14] = 9;
        with_checksum(page)
    });
    let other: Vec<_> = other.collect();
    let mixed = [&own[..1], &other[..1], &own[1..], &other[1..]].concat();
    assert_eq!(decode(mixed.concat(), &owner()).unwrap(), own.concat());
}

#[test]
fn audio_without_a_complete_opus_stream_is_rejected() {
    let good = pages(&silence(120));
    let missing = |index: usize| {
        let mut pages = good.clone();
        pages.remove(index);
        decode(pages.concat(), &owner())
    };
    assert!(is_damaged(&missing(0)), "no head");
    assert!(is_damaged(&missing(1)), "no tags");
    assert!(
        is_damaged(&decode(good[..2].concat(), &owner())),
        "no audio"
    );
    let mut continued = good.clone();
    continued[3][5] |= 1;
    continued[3] = with_checksum(continued[3].clone());
    let continued = decode(continued.concat(), &owner());
    assert!(is_damaged(&continued), "the start of a packet is missing");
}

/// The packets that all pieces have together.
fn packets(files: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut packets = Vec::new();
    for file in files {
        for page in &pages(file)[2..] {
            let mut data = &page[27 + usize::from(page[26])..];
            let mut packet = Vec::new();
            for &size in &page[27..27 + usize::from(page[26])] {
                let (part, rest) = data.split_at(usize::from(size));
                packet.extend_from_slice(part);
                data = rest;
                if size < 255 {
                    packets.push(std::mem::take(&mut packet));
                }
            }
        }
    }
    packets
}

#[test]
fn live_audio_comes_in_playable_pieces_whatever_the_packet_size() {
    let audio: Vec<_> = (1..=120u8).map(|value| vec![value; 40]).collect();
    let file = encode(&audio);
    for input in [file.clone(), sealed(&file, (0, 0)), sealed(&file, (4, 777))] {
        for size in [1, 37, 208, input.len()] {
            let mut decoder = LiveDecoder::new(owner());
            let mut pieces = Vec::new();
            for (index, data) in input.chunks(size).enumerate() {
                pieces.extend(decoder.push((index * size) as u32, data).unwrap());
            }
            assert_eq!(pieces.len(), 7, "one for each page with audio");
            assert_eq!(packets(&pieces), audio);
            for piece in pieces {
                assert_eq!(decode(piece.clone(), &owner()).unwrap(), piece);
            }
        }
    }
}

#[test]
fn live_audio_joins_a_packet_that_continues_on_the_next_page() {
    let packet: Vec<u8> = (0..=254).chain(0..45).collect();
    let mut pages = pages(&encode(&[&packet]));
    let last = pages.pop().unwrap();
    // 300 bytes: lacing 255 on one page, and 45 on the next.
    let page = |flags: u8, position: u64, lacing: u8, data: &[u8]| {
        let mut page = last[..27].to_vec();
        page[5] = flags;
        page[6..14].copy_from_slice(&position.to_le_bytes());
        page[26] = 1;
        page.push(lacing);
        page.extend_from_slice(data);
        with_checksum(page)
    };
    pages.push(page(0, u64::MAX, 255, &packet[..255]));
    pages.push(page(5, 960, 45, &packet[255..]));
    let mut decoder = LiveDecoder::new(owner());
    let pieces = decoder.push(0, &pages.concat()).unwrap();
    assert_eq!(packets(&pieces), [packet]);
    assert_eq!(decode(pages.concat(), &owner()).unwrap(), pages.concat());
}

#[test]
fn live_audio_stops_at_a_gap_or_at_damage() {
    let file = sealed(&silence(120), (0, 0));
    let mut decoder = LiveDecoder::new(owner());
    decoder.push(0, &file[..600]).unwrap();
    assert!(is_damaged(&decoder.push(601, &file[601..700])));
    // A whole page is missing, so every page that arrives is intact.
    let pages = pages(&silence(120));
    let mut decoder = LiveDecoder::new(owner());
    decoder.push(0, &pages[..3].concat()).unwrap();
    let after = pages[..4].concat().len() as u32;
    assert!(is_damaged(&decoder.push(after, &pages[4])));
    let mut decoder = LiveDecoder::new(owner());
    let mut damaged = file.clone();
    damaged[HEADER + 200] ^= 1;
    assert!(is_damaged(&decoder.push(0, &damaged)));
    let mut decoder = LiveDecoder::new(key_pair(1));
    assert!(decoder.push(0, &file).is_err(), "another owner");
}
