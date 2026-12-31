//! Downloads and deletions, against the simulated recorder.

#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

mod common;

use std::time::Duration;

use common::{Bench, block_on, event};
use futures_lite::future::or;
use plaud_simulator::{CommandFault, FileFault, Options};
use recorders_core::{
    CancelToken, Download, Event, Phase, Recorder, RecorderError, Recording, Result,
};
use recorders_plaud::testing::silence;
use sha2::{Digest, Sha256};

/// 95 seconds, in 700 packets.
const LONG: u32 = 1_789_910_000;

async fn long(recorder: &Recorder) -> Recording {
    let recordings = recorder.recordings().await.unwrap();
    let mut recordings = recordings.into_iter();
    let found = recordings.find(|recording| recording.id == LONG.to_string());
    found.unwrap()
}

/// Fails the download at one packet, and downloads again.
async fn after(
    bench: &Bench,
    fault: FileFault,
) -> (RecorderError, Result<std::sync::Arc<Download>>) {
    let recorder = bench.connected().await;
    let recording = long(&recorder).await;
    bench
        .air
        .with(|recorder, _| recorder.fail_file_packet(100, fault));
    let first = recorder.download(recording.clone(), bench.path()).await;
    let error = first.unwrap_err();
    assert!(
        bench.directory.path().read_dir().unwrap().all(|entry| entry
            .unwrap()
            .path()
            .extension()
            .unwrap()
            == "partial")
    );
    let recorder = match error {
        RecorderError::NoReply | RecorderError::Disconnected { .. } => bench.connected().await,
        _ => recorder,
    };
    (error, recorder.download(recording, bench.path()).await)
}

fn is_playable(download: &Download) -> bool {
    std::fs::read(download.copy().path()).unwrap() == silence(95 * 50)
}

fn sha256(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn assert_source(bench: &Bench, download: &Download) {
    let copy = download.copy();
    let source = copy.source_digest().unwrap();
    let encrypted = bench.air.with(|recorder, _| recorder.file(LONG).unwrap());
    assert_eq!(source.recorder_serial, Options::default().serial);
    assert_eq!(source.recording, copy.recording());
    assert_eq!(source.recording.id, LONG.to_string());
    assert_eq!(source.recording.bytes, encrypted.len() as u64);
    assert_eq!(source.sha256_hex, sha256(&encrypted));
    let opus = std::fs::read(copy.path()).unwrap();
    assert_ne!(source.sha256_hex, sha256(&opus));
}

#[test]
fn downloads_a_playable_file() {
    block_on(async {
        let bench = Bench::new(Options::default()).await;
        let recorder = bench.connected().await;
        let recording = long(&recorder).await;
        // Android decoders need a file with only the audio stream.
        let download = recorder.download(recording, bench.path()).await.unwrap();
        assert!(download.copy().path().ends_with(".opus"));
        assert!(is_playable(&download));
        assert_source(&bench, &download);
        // It hears about the end of every transfer, also of a complete one.
        assert_eq!(bench.commands().last(), Some(&29));
    });
}

#[test]
fn a_repeated_packet_does_no_harm() {
    block_on(async {
        let bench = Bench::new(Options::default()).await;
        let recorder = bench.connected().await;
        let recording = long(&recorder).await;
        bench
            .air
            .with(|recorder, _| recorder.fail_file_packet(3, FileFault::Repeat));
        let download = recorder.download(recording, bench.path()).await.unwrap();
        assert!(is_playable(&download));
    });
}

#[test]
fn an_interrupted_download_continues() {
    block_on(async {
        type Expected = fn(&RecorderError) -> bool;
        let faults: [(FileFault, u32, Expected); 4] = [
            (
                FileFault::Lose,
                100,
                |error| matches!(error, RecorderError::InvalidData { reason } if reason.contains("skipped")),
            ),
            (FileFault::Stall, 100, |error| {
                *error == RecorderError::NoReply
            }),
            (FileFault::Abort, 100, |error| {
                matches!(error, RecorderError::Refused { .. })
            }),
            // The packets that were on their way are lost too.
            (FileFault::DropLink, 96, |error| {
                matches!(error, RecorderError::Disconnected { .. })
            }),
        ];
        for (fault, kept, expected) in faults {
            let bench = Bench::new(Options::default()).await;
            let start = bench.clock.now();
            let (error, second) = after(&bench, fault).await;
            assert!(bench.clock.now() - start < Duration::from_secs(20));
            assert!(expected(&error), "{fault:?}: {error:?}");
            let second = second.unwrap();
            assert!(is_playable(&second), "{fault:?}");
            assert_source(&bench, &second);
            assert_eq!(bench.starts(), [0, kept * 208], "{fault:?}");
        }
    });
}

#[test]
fn a_damaged_download_starts_over() {
    block_on(async {
        let bench = Bench::new(Options::default()).await;
        let (error, second) = after(&bench, FileFault::Damage).await;
        assert!(
            matches!(error, RecorderError::InvalidData { reason } if reason.contains("checksum"))
        );
        let second = second.unwrap();
        assert!(is_playable(&second));
        assert_source(&bench, &second);
        assert_eq!(bench.starts(), [0, 0]);
    });
}

#[test]
fn an_intact_cached_copy_preserves_its_source_digest() {
    block_on(async {
        let bench = Bench::new(Options::default()).await;
        let recorder = bench.connected().await;
        let recording = long(&recorder).await;
        let first = recorder
            .download(recording.clone(), bench.path())
            .await
            .unwrap()
            .copy();
        recorder.disconnect().await;

        let recorder = bench.connected().await;
        let cached = recorder
            .download(recording.clone(), bench.path())
            .await
            .unwrap()
            .copy();
        assert_eq!(cached.source_digest(), first.source_digest());
        assert_eq!(cached.path(), first.path());
        assert_eq!(bench.starts(), [0]);

        let original = cached.source_digest().unwrap().sha256_hex;
        let changed = cached.path().replace(&original, &"0".repeat(64));
        std::fs::rename(cached.path(), changed).unwrap();
        let repaired = recorder.download(recording, bench.path()).await.unwrap();
        assert_source(&bench, &repaired);
        assert_eq!(bench.starts(), [0, 0]);
    });
}

#[test]
fn a_cancelled_download_stops_the_recorder_and_continues_later() {
    block_on(async {
        let bench = Bench::real_time().await;
        let recorder = bench.connected().await;
        let recording = long(&recorder).await;
        // Nothing arrives after some packets, so the download is still running.
        bench
            .air
            .with(|recorder, _| recorder.fail_file_packet(60, FileFault::Stall));
        let token = CancelToken::new();
        let cancellable = recorder.with_cancel(token.clone());
        let download = cancellable.download(recording.clone(), bench.path());
        let cancel = async {
            event(&recorder, |event| {
                matches!(event, Event::DownloadProgress { bytes: 12_480, .. })
            })
            .await;
            token.cancel();
            std::future::pending().await
        };
        let error = or(download, cancel).await.unwrap_err();
        assert_eq!(error, RecorderError::Cancelled);
        assert_eq!(bench.commands().last(), Some(&29));
        // The same connection goes on.
        recorder.status().await.unwrap();
        let download = recorder.download(recording, bench.path()).await.unwrap();
        assert!(is_playable(&download));
        assert_eq!(bench.starts(), [0, 12_480]);
        assert_eq!(bench.air.connections(), 1);
    });
}

#[test]
fn a_recording_that_starts_interrupts_a_download() {
    block_on(async {
        let bench = Bench::new(Options::default()).await;
        let recorder = bench.connected().await;
        let recording = long(&recorder).await;
        bench
            .air
            .with(|recorder, _| recorder.fail_file_packet(300, FileFault::PressButton));
        let busy = recorder.download(recording, bench.path()).await;
        assert_eq!(busy.unwrap_err(), RecorderError::Busy);
        let phase = recorder.status().await.unwrap().phase;
        assert!(matches!(phase, Phase::Recording { .. }));
    });
}

#[test]
fn a_download_that_the_recorder_refuses_leaves_the_connection() {
    block_on(async {
        let bench = Bench::new(Options::default()).await;
        let recorder = bench.connected().await;
        let recording = long(&recorder).await;
        bench
            .air
            .with(|recorder, _| recorder.fail_command(28, CommandFault::Status(2)));
        let refused = recorder.download(recording.clone(), bench.path()).await;
        assert!(matches!(refused, Err(RecorderError::Refused { .. })));
        recorder.download(recording, bench.path()).await.unwrap();
    });
}

#[test]
fn a_lost_answer_to_the_stop_does_not_spoil_the_download() {
    block_on(async {
        let bench = Bench::new(Options::default()).await;
        let recorder = bench.connected().await;
        let recording = long(&recorder).await;
        bench
            .air
            .with(|recorder, _| recorder.fail_command(29, CommandFault::LoseReply));
        let download = recorder.download(recording, bench.path()).await.unwrap();
        assert!(is_playable(&download));
        recorder.status().await.unwrap();
    });
}

#[test]
fn a_recording_for_another_key_is_kept_for_the_right_account() {
    block_on(async {
        // One in 245 wrong keys looks valid and then finds damage. Three do not.
        let mut bench = Bench::new(Options::default()).await;
        let recorder = bench.connected().await;
        // The simulated recorder encrypts for the account that lists first.
        recorder.recordings().await.unwrap();
        recorder.disconnect().await;
        let owner = bench.account.clone();
        bench.cloud.change_key();
        let account = bench.cloud.sign_in().await.unwrap();
        bench.use_account(account);
        let recorder = bench.connected().await;
        let mut unauthorized = Vec::new();
        for recording in recorder.recordings().await.unwrap() {
            let download = recorder.download(recording.clone(), bench.path()).await;
            if download.unwrap_err() == RecorderError::Unauthorized {
                unauthorized.push(recording);
            }
        }
        let recording = unauthorized.pop().unwrap();
        recorder.disconnect().await;
        bench.use_account(owner);
        let recorder = bench.connected().await;
        let transfers = bench.starts().len();
        recorder.download(recording, bench.path()).await.unwrap();
        assert_eq!(bench.starts().len(), transfers, "no byte was sent again");
    });
}

/// Downloads the long recording and deletes it.
async fn delete(bench: &Bench, fault: Option<CommandFault>) -> Result<()> {
    let recorder = bench.connected().await;
    let recording = long(&recorder).await;
    let download = recorder.download(recording, bench.path()).await.unwrap();
    bench.air.with(|recorder, _| {
        if let Some(fault) = fault {
            recorder.fail_command(30, fault);
        }
    });
    recorder.delete(download.copy()).await
}

fn stores(bench: &Bench) -> bool {
    bench
        .air
        .with(|recorder, _| recorder.recordings().contains(&LONG))
}

#[test]
fn deletes_a_recording_that_was_downloaded() {
    block_on(async {
        let bench = Bench::new(Options::default()).await;
        delete(&bench, None).await.unwrap();
        assert!(!stores(&bench));
        assert_eq!(bench.commands()[bench.commands().len() - 3..], [30, 3, 26]);

        let bench = Bench::new(Options::default()).await;
        let busy = delete(&bench, Some(CommandFault::Status(1))).await;
        assert_eq!(busy, Err(RecorderError::Busy));
        assert!(stores(&bench));

        let bench = Bench::new(Options::default()).await;
        let refused = delete(&bench, Some(CommandFault::Status(9))).await;
        assert!(matches!(refused, Err(RecorderError::Refused { .. })));

        for fault in [CommandFault::LoseReply, CommandFault::Ignore] {
            let bench = Bench::new(Options::default()).await;
            let unknown = delete(&bench, Some(fault)).await;
            assert_eq!(unknown, Err(RecorderError::UnknownOutcome));
            assert_eq!(stores(&bench), fault == CommandFault::Ignore);
        }
    });
}

#[test]
fn downloads_a_recording_of_an_hour() {
    block_on(async {
        let options = Options {
            recordings: vec![(LONG, Duration::from_secs(60 * 60))],
            ..Options::default()
        };
        let bench = Bench::new(options).await;
        let recorder = bench.connected().await;
        let recording = long(&recorder).await;
        assert!(recording.bytes > 5_000_000);
        let download = recorder.download(recording, bench.path()).await.unwrap();
        assert!(std::fs::read(download.copy().path()).unwrap() == silence(180_000));
    });
}
