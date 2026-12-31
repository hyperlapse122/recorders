//! Live audio, against the simulated recorder. The clock is real, because the
//! recorder has to run on while the test does not wait; `advance` skips ahead.

#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

mod common;

use std::{sync::Arc, time::Duration};

use common::{Bench, block_on};
use plaud_simulator::{CommandFault, FileFault, NotePro, Options};
use recorders_core::{Phase, Recorder, RecorderError};
use recorders_plaud::{PlaudLiveAudio, PlaudRecorder, testing::silence};

async fn recording() -> (Bench, Arc<Recorder>, Arc<PlaudRecorder>) {
    let bench = Bench::real_time().await;
    let (recorder, plaud) = bench.plaud().await;
    recorder.start().await.unwrap();
    (bench, recorder, plaud)
}

/// One page of 18 packets is one piece, so a second has almost three.
async fn take(live: &PlaudLiveAudio, pieces: usize) {
    for index in 0..pieces {
        let piece = live.next().await.unwrap();
        assert!(piece.unwrap() == silence(18), "piece {index}");
    }
}

/// Waits until the recorder heard about the end `times` times. The driver says it
/// when no call waits, so the next call can come first.
async fn told_about_the_end(bench: &Bench, recorder: &Recorder, times: usize) {
    let start = bench.clock.now();
    while bench.count(29) < times {
        assert!(bench.clock.now() - start < Duration::from_secs(5));
        recorder.status().await.unwrap();
    }
    assert_eq!(bench.count(29), times);
}

#[test]
fn live_audio_follows_a_recording_until_it_pauses() {
    block_on(async {
        let (bench, recorder, plaud) = recording().await;
        bench.air.advance(Duration::from_secs(3));
        let live = plaud.live_audio().await.unwrap();
        take(&live, 3).await;
        // Other commands work in between.
        assert_eq!(
            recorder.status().await.unwrap().battery.unwrap().percent,
            82
        );
        plaud.set_beacon(true).await.unwrap();
        bench.air.advance(Duration::from_secs(2));
        take(&live, 2).await;

        recorder.pause().await.unwrap();
        while live.next().await.unwrap().is_some() {}
        assert_eq!(live.next().await, Ok(None));
        recorder.resume().await.unwrap();
        let again = plaud.live_audio().await.unwrap();
        take(&again, 5).await;
        recorder.stop().await.unwrap();
        while again.next().await.unwrap().is_some() {}
        told_about_the_end(&bench, &recorder, 2).await;
        assert_eq!(bench.count(28), 2);

        let recording = recorder.recordings().await.unwrap().remove(0);
        recorder.download(recording, bench.path()).await.unwrap();
    });
}

#[test]
fn live_audio_needs_a_recording_and_runs_once() {
    block_on(async {
        let bench = Bench::real_time().await;
        let (recorder, plaud) = bench.plaud().await;
        let idle = plaud.live_audio().await.unwrap_err();
        assert!(matches!(idle, RecorderError::Refused { .. }));
        recorder.start().await.unwrap();
        let live = plaud.live_audio().await.unwrap();
        let second = plaud.live_audio().await.unwrap_err();
        assert_eq!(second, RecorderError::Busy);
        assert_eq!(recorder.recordings().await, Err(RecorderError::Busy));

        live.stop().await.unwrap();
        assert_eq!(live.next().await, Ok(None));
        assert_eq!(bench.commands().last(), Some(&29));
        let phase = recorder.status().await.unwrap().phase;
        assert!(matches!(phase, Phase::Recording { .. }));
        let live = plaud.live_audio().await.unwrap();
        // Nobody reads this one any more, so another may start.
        drop(live);
        let live = plaud.live_audio().await.unwrap();
        bench.air.advance(Duration::from_secs(1));
        take(&live, 1).await;
        assert_eq!(bench.count(29), 2);
    });
}

#[test]
fn live_audio_that_nobody_keeps_is_stopped() {
    block_on(async {
        let (bench, recorder, plaud) = recording().await;
        drop(plaud.live_audio().await.unwrap());
        bench.air.advance(Duration::from_secs(2));
        // The next page tells the driver that nobody wants it.
        told_about_the_end(&bench, &recorder, 1).await;
    });
}

#[test]
fn live_audio_ends_with_the_reason() {
    block_on(async {
        let error = async |fault| {
            let (bench, recorder, plaud) = recording().await;
            bench
                .air
                .with(|recorder, _| recorder.fail_file_packet(4, fault));
            let live = plaud.live_audio().await.unwrap();
            bench.air.advance(Duration::from_secs(3));
            let error = loop {
                match live.next().await {
                    Ok(Some(_)) => {}
                    Ok(None) => panic!("no error"),
                    Err(error) => break error,
                }
            };
            assert_eq!(live.next().await, Err(error.clone()), "it stays");
            (bench, recorder, error)
        };
        for fault in [FileFault::Lose, FileFault::Damage] {
            let (bench, recorder, error) = error(fault).await;
            assert!(matches!(error, RecorderError::InvalidData { .. }));
            // Only the live audio ended.
            told_about_the_end(&bench, &recorder, 1).await;
        }
        let (_, recorder, error) = error(FileFault::DropLink).await;
        assert!(matches!(error, RecorderError::Disconnected { .. }));
        assert!(recorder.status().await.is_err());
    });
}

#[test]
fn live_audio_ends_when_nothing_arrives() {
    block_on(async {
        let bench = Bench::new(Options::default()).await;
        let (recorder, plaud) = bench.plaud().await;
        recorder.start().await.unwrap();
        bench
            .air
            .with(|recorder, _| recorder.fail_file_packet(0, FileFault::Stall));
        let live = plaud.live_audio().await.unwrap();
        assert_eq!(live.next().await, Err(RecorderError::NoReply));
        told_about_the_end(&bench, &recorder, 1).await;
    });
}

#[test]
fn unread_live_audio_has_a_limit() {
    block_on(async {
        let (bench, recorder, plaud) = recording().await;
        let live = plaud.live_audio().await.unwrap();
        bench.air.advance(Duration::from_secs(700));
        while bench.count(29) == 0 {
            recorder.status().await.unwrap();
        }
        take(&live, 1_700).await;
        let error = loop {
            if let Err(error) = live.next().await {
                break error;
            }
        };
        assert!(matches!(error, RecorderError::Refused { reason } if reason.contains("unread")));
    });
}

#[test]
fn a_refused_start_leaves_no_live_audio() {
    block_on(async {
        let (bench, _, plaud) = recording().await;
        bench
            .air
            .with(|recorder, _| recorder.fail_command(28, CommandFault::Status(2)));
        let refused = plaud.live_audio().await.unwrap_err();
        assert!(matches!(refused, RecorderError::Refused { .. }));
        plaud.live_audio().await.unwrap();
    });
}

#[test]
fn a_disconnection_ends_live_audio() {
    block_on(async {
        let (bench, _, plaud) = recording().await;
        let live = plaud.live_audio().await.unwrap();
        bench.air.with(NotePro::disconnect);
        let error = live.next().await.unwrap_err();
        assert!(matches!(error, RecorderError::Disconnected { .. }));
    });
}
