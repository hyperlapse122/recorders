//! The unmodified application of a local V67585 file, and the driver against it.
//!
//! These tests need Renode and the file. See docs/plaud/firmware.md:
//! `PLAUD_NOTE_PRO_FIRMWARE=… cargo test -p plaud-firmware --test firmware -- --ignored`

#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

use std::{
    fs::File,
    future::Future,
    io::Read,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures_lite::future::{block_on, or};
use plaud_firmware::{Board, Options};
use plaud_simulator::Cloud;
use recorders_core::{
    Bluetooth, Event, GattProfile, IfUnregistered, Phase, PlatformError, Recorder, RecorderClient,
    RecorderError, WriteKind,
};
use recorders_plaud::{
    PlaudAccount, plaud_driver, plaud_recorder, plaud_sign_in,
    testing::{KeyPacket, SIGNATURE, wire},
};

async fn boot(options: Options) -> Board {
    let path = std::env::var_os("PLAUD_NOTE_PRO_FIRMWARE")
        .expect("set PLAUD_NOTE_PRO_FIRMWARE to the V67585 update, see docs/plaud/firmware.md");
    Board::boot(Path::new(&path), options).await.unwrap()
}

/// Runs `future` for at most some seconds of the board.
async fn limited<T>(board: &Board, seconds: u64, future: impl Future<Output = T>) -> Option<T> {
    let clock = board.clock();
    let end = clock.now() + Duration::from_secs(seconds);
    or(async { Some(future.await) }, async {
        clock.sleep_until(end).await;
        None
    })
    .await
}

async fn pass(board: &Board, seconds: u64) {
    limited(board, seconds, std::future::pending::<()>()).await;
}

async fn until(board: &Board, what: &str, mut check: impl FnMut() -> bool) {
    let clock = board.clock();
    let end = clock.now() + Duration::from_secs(60);
    while !check() {
        assert!(board.is_running(), "Renode stopped before: {what}");
        assert!(clock.now() < end, "{what}: {:#?}", board.log());
        clock
            .sleep_until(clock.now() + Duration::from_millis(100))
            .await;
    }
}

/// The replacement ROM reports what it lacks, and the application may still go on.
fn assert_rom_was_complete(board: &Board) {
    for line in board.log() {
        for problem in ["rom: missing", "exhausted", "panic", "is full"] {
            assert!(!line.contains(problem), "{line}");
        }
    }
}

fn count(board: &Board, text: &str) -> usize {
    board
        .log()
        .iter()
        .filter(|line| line.contains(text))
        .count()
}

/// Opus packets that differ, so that a file shows which of them arrived.
fn packets(count: u8) -> Vec<[u8; 80]> {
    let packet = |index| {
        let mut packet = [index; 80];
        packet[..2].copy_from_slice(&[0x4b, 0x41]);
        packet
    };
    (0..count).map(packet).collect()
}

/// An Ogg Opus file with one packet on each page.
fn opus_file(packets: &[[u8; 80]]) -> Vec<u8> {
    let headers = [&b"OpusHead\x01\x01"[..], b"OpusTags"];
    let mut file = Vec::new();
    for packet in headers
        .into_iter()
        .chain(packets.iter().map(|packet| &packet[..]))
    {
        file.extend_from_slice(b"OggS\0");
        file.extend_from_slice(&[0; 21]);
        file.extend_from_slice(&[1, packet.len() as u8]);
        file.extend_from_slice(packet);
    }
    file
}

fn contains(data: &[u8], wanted: &[u8]) -> bool {
    data.windows(wanted.len()).any(|part| part == wanted)
}

fn client(board: &Board, account: Arc<PlaudAccount>) -> Arc<RecorderClient> {
    let drivers = vec![plaud_driver(account)];
    RecorderClient::with_clock(Arc::new(board.clone()), None, drivers, board.clock())
}

async fn connect(client: &RecorderClient) -> Result<Arc<Recorder>, RecorderError> {
    let found = client.discover(Duration::from_secs(10)).await?;
    client.connect(found[0].clone(), IfUnregistered::Fail).await
}

fn is_visible(board: &Board) -> bool {
    board
        .screen()
        .is_some_and(|screen| screen.visible && screen.pixels.iter().any(|pixel| *pixel != 0))
}

#[test]
#[ignore = "requires Renode and PLAUD_NOTE_PRO_FIRMWARE"]
fn the_application_draws_its_screens_and_advertises_its_state() {
    block_on(async {
        let cloud = Cloud::new();
        let account = cloud.sign_in().await.unwrap();
        let unbound = async {
            let board = boot(Options {
                bound: false,
                ..Options::default()
            })
            .await;
            // The pairing code shows without a press.
            until(&board, "the pairing screen", || is_visible(&board)).await;
            let result = connect(&client(&board, account.clone())).await;
            assert_eq!(result.err(), Some(RecorderError::NotRegistered));
            assert_rom_was_complete(&board);
            board.screen().unwrap().pixels
        };
        let pairing = unbound.await;

        let serial = "8810B0000000000F";
        let board = boot(Options {
            serial: serial.into(),
            ..Options::default()
        })
        .await;
        let found = client(&board, account)
            .discover(Duration::from_secs(10))
            .await;
        let found = &found.unwrap()[0];
        assert_eq!((&*found.serial, found.registered), (serial, Some(true)));
        // Build 67585 in a u24, and protocol 20.
        let data = &found.advertisement.manufacturer_data[0].data;
        assert_eq!(data.len(), 23);
        assert_eq!((&data[5..8], &data[18..20]), (&[1, 8, 1][..], &[20, 0][..]));

        board.tap_button().unwrap();
        until(&board, "the home screen", || is_visible(&board)).await;
        let home = board.screen().unwrap().pixels;
        assert!(home != pairing);
        board.set_charging(true).unwrap();
        until(&board, "the charger on the display", || {
            is_visible(&board) && board.screen().unwrap().pixels != home
        })
        .await;
        assert_rom_was_complete(&board);
    });
}

/// Reads the start of the card, where a new file system places its first files.
fn stored(card: &Path) -> Vec<u8> {
    let mut data = Vec::new();
    let file = File::open(card).unwrap();
    file.take(64 << 20).read_to_end(&mut data).unwrap();
    data
}

#[test]
#[ignore = "requires Renode and PLAUD_NOTE_PRO_FIRMWARE"]
fn a_long_press_records_the_sound_to_a_file() {
    block_on(async {
        let directory = tempfile::tempdir().unwrap();
        let card = directory.path().join("card");
        let seconds = || {
            let now = SystemTime::now().duration_since(UNIX_EPOCH);
            now.unwrap().as_secs()
        };
        let booted = seconds();
        let board = boot(Options {
            card: Some(card.clone()),
            ..Options::default()
        })
        .await;
        let sound = packets(200);
        board.play(&opus_file(&sound)).unwrap();
        assert!(!contains(&stored(&card), b"OpusHead"));

        let press = async |what| {
            let vibrations = board.vibrations();
            board.press_record().unwrap();
            until(&board, what, || board.vibrations() > vibrations).await;
        };
        press("the motor confirms the start").await;
        until(&board, "the file holds the sound", || {
            contains(&stored(&card), &sound[100])
        })
        .await;
        press("the motor confirms the stop").await;
        // The second recording needs a restart of the recording processor.
        let mut later = [0xee; 80];
        later[..2].copy_from_slice(&[0x4b, 0x41]);
        board.play(&opus_file(&[later; 100])).unwrap();
        press("the motor confirms the second start").await;
        until(&board, "the second file holds the sound", || {
            contains(&stored(&card), &later)
        })
        .await;
        press("the motor confirms the second stop").await;

        // The name of a recording is its start time, which the application counts by itself.
        let log = board.log().join("\n");
        let (_, start) = log.split_once("record start success, session_id=").unwrap();
        let start: u64 = start.split(',').next().unwrap().parse().unwrap();
        // The board gets the time of the host at its start and may fall behind afterwards.
        let expected = booted.saturating_sub(5)..seconds() + 5;
        assert!(expected.contains(&start), "started at {start}");

        let data = stored(&card);
        assert!(contains(&data, b"OpusHead"));
        // The application drops the first packets of a recording.
        for packet in &sound[4..=100] {
            assert!(contains(&data, packet), "packet {} is missing", packet[2]);
        }

        // The application notices two presses in a row.
        let presses = count(&board, "key_state=PRESS");
        let starts = count(&board, "record start success");
        board.press_record().unwrap();
        board.press_record().unwrap();
        until(&board, "both presses", || {
            count(&board, "key_state=PRESS") == presses + 2
                && count(&board, "record start success") == starts + 1
        })
        .await;
        assert_rom_was_complete(&board);
    });
}

#[test]
#[ignore = "requires Renode and PLAUD_NOTE_PRO_FIRMWARE"]
fn the_application_refuses_a_stranger_and_a_halted_processor_is_silent() {
    block_on(async {
        let board = boot(Options::default()).await;
        // The simulated service signs with bytes that Plaud did not make.
        let account = Cloud::new().sign_in().await.unwrap();
        let client = client(&board, account);
        let failures = |board: &Board| count(board, "signature failed");
        // The second connection shows that the application accepts phones again.
        for round in 1..=2 {
            let result = connect(&client).await;
            let error = result.err().unwrap();
            assert!(
                matches!(error, RecorderError::Disconnected { .. }),
                "{error}"
            );
            until(&board, "the application names the failed check", || {
                // The driver tries a lost connection three times.
                failures(&board) >= 3 * round
            })
            .await;
        }

        board.set_halted(true).unwrap();
        assert_eq!(connect(&client).await.err(), Some(RecorderError::NoReply));
        assert_eq!(failures(&board), 6);
        board.set_halted(false).unwrap();
        let error = connect(&client).await.err().unwrap();
        assert!(
            matches!(error, RecorderError::Disconnected { .. }),
            "{error}"
        );
        assert_rom_was_complete(&board);
    });
}

#[test]
#[ignore = "requires Renode and PLAUD_NOTE_PRO_FIRMWARE"]
fn only_a_running_processor_answers_a_malformed_signature() {
    block_on(async {
        let board = boot(Options::default()).await;
        let phone = board.peripheral("note-pro".into()).unwrap();
        let connect = async || {
            let profile = GattProfile {
                service: wire::SERVICE.into(),
                notify: wire::NOTIFY.into(),
                write: wire::WRITE.into(),
            };
            let connected = limited(&board, 10, phone.connect(profile)).await;
            connected.expect("a connection in time").unwrap();
        };
        let malformed = KeyPacket::split(SIGNATURE, &[0]).unwrap().remove(0);
        let exchange = async || {
            let answer = async {
                let kind = WriteKind::WithResponse;
                phone.write(malformed.clone(), kind).await?;
                phone.receive().await
            };
            limited(&board, 5, answer).await
        };

        connect().await;
        // Only one phone fits, and the recorder hides from others.
        let others = board.scan(Vec::new(), Duration::from_secs(1)).await;
        assert_eq!(others, Ok(Vec::new()));
        // It also ends a silent connection, but only after 15 seconds.
        assert_eq!(exchange().await, Some(Err(PlatformError::Disconnected)));

        connect().await;
        board.set_halted(true).unwrap();
        assert_eq!(exchange().await, None);
    });
}

/// Reads one line of a file, so that no secret appears in the environment.
fn secret(name: &str) -> String {
    let path = std::env::var_os(name).unwrap_or_else(|| panic!("set {name} to the path of a file"));
    let text = std::fs::read_to_string(path).unwrap_or_else(|_| panic!("cannot read {name}"));
    text.trim().to_owned()
}

/// Waits for the button to change the phase.
async fn phase(board: &Board, recorder: &Recorder, wanted: impl Fn(&Phase) -> bool) -> Phase {
    let changed = limited(board, 10, async {
        loop {
            if let Event::PhaseChanged { phase } = recorder.next_event().await.unwrap()
                && wanted(&phase)
            {
                return phase;
            }
        }
    });
    changed.await.expect("an event in time")
}

/// Only the account service can sign a serial number, and it signs those of its own recorders.
#[test]
#[ignore = "requires a Plaud account that owns a Note Pro, see docs/plaud/firmware.md"]
fn the_owner_controls_the_application() {
    block_on(async {
        let account = plaud_sign_in(
            secret("PLAUD_EMAIL_FILE"),
            secret("PLAUD_PASSWORD_FILE"),
            secret("PLAUD_RESPONSE_KEY_FILE"),
        )
        .await
        .expect("sign in");
        let board = boot(Options {
            serial: secret("PLAUD_SERIAL_FILE"),
            ..Options::default()
        })
        .await;
        let sound = packets(255);
        board.play(&opus_file(&sound)).unwrap();
        let client = client(&board, account);
        let recorder = connect(&client).await.expect("connect");
        let plaud = plaud_recorder(recorder.clone()).unwrap();
        let status = recorder.status().await.expect("status");
        assert_eq!(status.phase, Phase::Idle);
        assert_eq!(status.firmware.as_deref(), Some("V67585"));
        let battery = status.battery.unwrap();
        assert_eq!((battery.percent, battery.charging), (80, Some(false)));

        let is_recording = |phase: &Phase| matches!(phase, Phase::Recording { .. });
        assert!(is_recording(&recorder.start().await.expect("start")));
        let live = plaud.live_audio().await.expect("live audio");
        let heard = limited(&board, 10, live.next())
            .await
            .expect("sound in time");
        assert!(heard.expect("live audio").unwrap().starts_with(b"OggS"));
        live.stop().await.expect("stop the live audio");
        // The checks below need the first 100 packets, which are two seconds of sound.
        pass(&board, 3).await;
        let paused = recorder.pause().await.expect("pause");
        assert!(matches!(paused, Phase::Paused { .. }));
        assert!(is_recording(&recorder.resume().await.expect("resume")));
        assert_eq!(recorder.stop().await, Ok(Phase::Idle));
        while limited(&board, 1, recorder.next_event()).await.is_some() {}

        board.press_record().unwrap();
        let Phase::Recording { id: second } = phase(&board, &recorder, is_recording).await else {
            unreachable!()
        };
        // The application deletes a recording of less than about a second.
        pass(&board, 3).await;
        board.press_record().unwrap();
        phase(&board, &recorder, |phase| *phase == Phase::Idle).await;

        let listed = recorder.recordings().await.expect("list");
        let [last, first] = listed.as_slice() else {
            panic!("{} recordings", listed.len());
        };
        assert_eq!(Some(&last.id), second.as_ref());
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().to_str().unwrap();
        let download = recorder.download(first.clone(), path.into()).await;
        let copy = download.expect("download").copy();
        let file = std::fs::read(copy.path()).unwrap();
        // The application drops the first packets of a recording.
        for packet in &sound[4..=100] {
            assert!(contains(&file, packet), "packet {} is missing", packet[2]);
        }
        recorder.delete(copy).await.expect("delete");
        assert_eq!(recorder.recordings().await.expect("list").len(), 1);

        plaud.set_name("Desk recorder".into()).await.expect("name");
        board.set_charging(true).unwrap();
        pass(&board, 1).await;
        let status = recorder.status().await.expect("status");
        assert_eq!(status.battery.unwrap().charging, Some(true));
        recorder.disconnect().await;
        let recorder = connect(&client).await.expect("connect again");
        let status = recorder.status().await.expect("status");
        assert_eq!(status.name.as_deref(), Some("Desk recorder"));
        assert_rom_was_complete(&board);
    });
}
