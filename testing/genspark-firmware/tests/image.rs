//! Runs the manufacturer's firmware. Its files and the keys are not part of this
//! repository, so these tests are ignored by default. `docs/genspark/firmware.md`
//! lists the variables and the commands.

#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

mod common;

use std::{env, fs, path::Path};

use common::{Bench, Hands, client};
use futures_lite::future::block_on;
use genspark_firmware::{Board, Firmware, Run};

use tempfile::TempDir;

fn variable(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("set {name}, see docs/genspark/firmware.md"))
}

/// The firmware with a copy of the empty card.
fn firmware(directory: &TempDir) -> Firmware {
    let card = directory.path().join("card.img");
    fs::copy(variable("NOTE_FIRMWARE_CARD"), &card).unwrap();
    let key = variable("NOTE_FIRMWARE_KEY");
    Firmware {
        image: variable("NOTE_FIRMWARE_IMAGE").into(),
        rom: variable("NOTE_FIRMWARE_ROM").into(),
        key: u16::from_str_radix(key.trim_start_matches("0x"), 16)
            .expect("NOTE_FIRMWARE_KEY is hexadecimal"),
        card: Some(card),
        registered: true,
        renode: "renode".into(),
    }
}

struct Machine {
    board: Board,
    _directory: TempDir,
}

impl Hands for Machine {
    fn press_button(&mut self) {
        self.board.press_button().unwrap();
    }

    fn halt(&mut self, is_halted: bool) {
        for core in ["cpu", "cpu1"] {
            let command = format!("sysbus.{core} IsHalted {is_halted}");
            self.board.monitor(&command).unwrap();
        }
    }
}

async fn bench() -> Bench<Machine> {
    let directory = tempfile::tempdir().unwrap();
    let board = firmware(&directory).start().unwrap();
    let central = board.central();
    let keys = (variable("NOTE_APP_KEY"), variable("NOTE_AUTH_AES_KEY_HEX"));
    let client = client(&central, keys.0, keys.1);
    let machine = Machine {
        board,
        _directory: directory,
    };
    Bench::new(client, central, machine).await
}

#[test]
#[ignore = "needs the firmware image, the mask ROM, the keys and Renode"]
fn a_recording_streams_and_copies_and_the_link_opens_again() {
    block_on(async {
        let bench = bench().await;
        bench
            .a_recording_streams_and_copies_and_the_link_opens_again()
            .await;
    });
}

#[test]
#[ignore = "needs the firmware image, the mask ROM, the keys and Renode"]
fn a_recording_goes_on_without_a_link() {
    block_on(async { bench().await.a_recording_goes_on_without_a_link().await });
}

#[test]
#[ignore = "needs the firmware image, the mask ROM, the keys and Renode"]
fn a_halted_recorder_is_silent() {
    block_on(async { bench().await.a_halted_recorder_is_silent().await });
}

#[test]
#[ignore = "needs the firmware image, the mask ROM, the keys and Renode"]
fn the_button_starts_and_stops_a_recording() {
    block_on(async {
        bench()
            .await
            .the_button_starts_and_stops_a_recording()
            .await
    });
}

fn le(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .rev()
        .fold(0, |value, byte| value << 8 | u64::from(*byte))
}

/// Files in the root directory of an exFAT volume. Each must be stored in one run of clusters.
fn root_files(card: &Path) -> Vec<(String, Vec<u8>)> {
    let card = fs::read(card).unwrap();
    assert_eq!(&card[3..8], b"EXFAT");
    let sector = 1usize << card[108];
    let cluster = sector << card[109];
    let heap = le(&card[88..92]) as usize * sector;
    let at = |number: u64| heap + (number as usize - 2) * cluster;
    let root = &card[at(le(&card[96..100]))..][..cluster];

    let mut files = Vec::new();
    let mut entries = root
        .as_chunks::<32>()
        .0
        .iter()
        .take_while(|entry| entry[0] != 0);
    while let Some(entry) = entries.next() {
        if entry[0] != 0x85 {
            continue;
        }
        let stream = entries.next().unwrap();
        let name: Vec<u16> = (2..=entry[1])
            .flat_map(|_| entries.next().unwrap()[2..].as_chunks::<2>().0)
            .map(|unit| le(unit) as u16)
            .take(stream[3].into())
            .collect();
        let size = le(&stream[24..32]) as usize;
        assert!(size <= cluster, "one cluster is enough for this test");
        let data = card[at(le(&stream[20..24]))..][..size].to_vec();
        files.push((String::from_utf16(&name).unwrap(), data));
    }
    files
}

#[test]
#[ignore = "needs the firmware image, the mask ROM and Renode"]
fn the_firmware_records_a_tone_to_its_card() {
    let directory = tempfile::tempdir().unwrap();
    let firmware = firmware(&directory);
    let card = firmware.card.clone().unwrap();
    assert!(
        root_files(&card).is_empty(),
        "start from a formatted, empty card"
    );
    let before = fs::read(&firmware.image).unwrap();
    firmware.run(&Run::Record).unwrap();
    assert!(
        fs::read(&firmware.image).unwrap() == before,
        "the image must stay unmodified"
    );

    let files = root_files(&card);
    let index = files
        .iter()
        .find(|(name, _)| name == "uxfile.dat")
        .expect("the file index");
    let index = String::from_utf8(index.1.clone()).unwrap();
    let recordings: Vec<_> = files
        .iter()
        .filter(|(name, _)| name.ends_with(".raw"))
        .collect();
    let [(name, recording)] = recordings[..] else {
        panic!("expected one recording: {index}")
    };
    for field in [
        format!("\"name\":\"{name}\""),
        format!("\"size\":{}", recording.len()),
        format!("\"crc\":\"{}\"", crc32fast::hash(recording)),
    ] {
        assert!(index.contains(&field), "{index}");
    }
    // Mono Opus packets with one frame of 20 ms in 40 bytes: 3 to 6 seconds.
    let packets = recording.as_chunks::<40>();
    assert!(packets.1.is_empty());
    assert!(packets.0.iter().all(|packet| packet[0] & 7 == 0));
    assert!((150..300).contains(&packets.0.len()), "{}", packets.0.len());
}
