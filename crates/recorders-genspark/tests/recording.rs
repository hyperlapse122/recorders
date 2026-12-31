//! Recordings that the application or the button controls, and live audio.

#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

mod common;

use std::sync::Arc;

use common::{Bench, event};
use futures_lite::future::block_on;
use genspark_simulator::{Action, Options, Stored, tone};
use recorders_core::{CancelToken, Event, Phase, Recorder, RecorderError, SystemClock};
use recorders_genspark::{GensparkAudio, GensparkQuality, GensparkRecorder, genspark_recorder};

fn first() -> Phase {
    Phase::Recording {
        id: Some("REC00001.raw".into()),
    }
}

async fn phase(recorder: &Recorder) -> Phase {
    match event(recorder, |event| {
        matches!(event, Event::PhaseChanged { .. })
    })
    .await
    {
        Event::PhaseChanged { phase } => phase,
        _ => unreachable!(),
    }
}

async fn packets(recorder: &GensparkRecorder, count: usize) -> Vec<u8> {
    let mut heard = Vec::new();
    while heard.len() < count * 40 {
        match recorder.next_audio().await.unwrap() {
            GensparkAudio::Packets { packets } => heard.extend(packets.concat()),
            // Simulated time can pass a minute before this thread reads.
            GensparkAudio::Missed => {}
            other => panic!("{other:?}"),
        }
    }
    heard
}

#[test]
fn a_recording_starts_pauses_resumes_and_stops() {
    // In simulated time, the audio could overtake its reader and lose its start.
    let bench = Bench::build(Options::default(), false, Arc::new(SystemClock::default()));
    block_on(async {
        let (recorder, special) = bench.ready().await;
        assert_eq!(recorder.start().await.unwrap(), first());
        assert_eq!(phase(&recorder).await, first());
        assert_eq!(recorder.start().await, Err(RecorderError::Busy));
        assert_eq!(recorder.recordings().await, Err(RecorderError::Busy));
        assert!(matches!(
            recorder.resume().await,
            Err(RecorderError::Refused { .. })
        ));

        // The live audio is what the recorder stores.
        assert_eq!(packets(&special, 50).await[..2000], tone(50)[..]);
        let paused = Phase::Paused {
            id: Some("REC00001.raw".into()),
        };
        assert_eq!(recorder.pause().await.unwrap(), paused);
        assert_eq!(phase(&recorder).await, paused);
        assert_eq!(recorder.status().await.unwrap().phase, paused);
        assert!(matches!(
            recorder.pause().await,
            Err(RecorderError::Refused { .. })
        ));
        assert_eq!(recorder.resume().await.unwrap(), first());
        assert_eq!(recorder.stop().await.unwrap(), Phase::Idle);
        assert_eq!(recorder.stop().await.unwrap(), Phase::Idle);

        let listed = recorder.recordings().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "REC00001.raw");
        let sent = bench.note.commands("record");
        assert_eq!(
            sent,
            [
                "record#1#1#1",
                "record#2#1#1",
                "record#3#1#1",
                "record#0#1#1"
            ]
        );
    });
}

#[test]
fn every_quality_reaches_the_recorder() {
    let bench = Bench::new(Options::default());
    block_on(async {
        let (recorder, special) = bench.ready().await;
        for quality in [
            GensparkQuality::Zero,
            GensparkQuality::One,
            GensparkQuality::Two,
        ] {
            special.start_with_quality(quality).await.unwrap();
            recorder.stop().await.unwrap();
        }
        assert_eq!(
            bench.note.commands("record#1"),
            ["record#1#0#1", "record#1#1#1", "record#1#2#1"]
        );
    });
}

#[test]
fn the_button_controls_a_recording() {
    let bench = Bench::new(Options::default());
    block_on(async {
        let (recorder, special) = bench.ready().await;
        bench.note.press(Action::Start);
        assert_eq!(phase(&recorder).await, first());
        // The driver repeats the action, or the recorder would act alone.
        assert_eq!(bench.note.commands("record"), ["record#1#0#1"]);
        packets(&special, 10).await;
        bench.note.press(Action::Pause);
        assert!(matches!(phase(&recorder).await, Phase::Paused { .. }));
        bench.note.press(Action::Resume);
        assert_eq!(phase(&recorder).await, first());
        bench.note.press(Action::Stop);
        assert_eq!(phase(&recorder).await, Phase::Idle);
        assert_eq!(recorder.recordings().await.unwrap().len(), 1);
    });
}

#[test]
fn a_command_that_the_recorder_did_not_hear_is_repeated() {
    let bench = Bench::new(Options::default());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        bench.fault(|faults| faults.ignored_record_commands = 2);
        assert_eq!(recorder.start().await.unwrap(), first());
        assert_eq!(bench.note.commands("record").len(), 3);

        bench.fault(|faults| faults.ignored_record_commands = 100);
        assert_eq!(recorder.pause().await, Err(RecorderError::NoReply));
    });
}

#[test]
fn a_start_without_audio_is_refused_and_can_be_stopped() {
    let bench = Bench::new(Options::default());
    block_on(async {
        let (recorder, special) = bench.ready().await;
        bench.fault(|faults| faults.mute = true);
        let error = recorder.start().await.unwrap_err();
        assert!(matches!(error, RecorderError::Refused { .. }), "{error:?}");
        // It was confirmed, so asking again could start another one.
        assert_eq!(bench.note.commands("record").len(), 1);
        assert_eq!(special.next_audio().await.unwrap(), GensparkAudio::Silent);
        assert_eq!(recorder.status().await.unwrap().phase, first());
        assert_eq!(recorder.stop().await.unwrap(), Phase::Idle);
        assert_eq!(special.next_audio().await.unwrap(), GensparkAudio::Ended);
    });
}

#[test]
fn silence_in_a_recording_is_reported_but_does_not_end_it() {
    let bench = Bench::new(Options::default());
    block_on(async {
        let (recorder, special) = bench.ready().await;
        recorder.start().await.unwrap();
        bench.fault(|faults| faults.mute = true);
        while special.next_audio().await.unwrap() != GensparkAudio::Silent {}
        assert_eq!(recorder.status().await.unwrap().phase, first());
        bench.fault(|faults| faults.mute = false);
        packets(&special, 2).await;
        assert_eq!(recorder.stop().await.unwrap(), Phase::Idle);
    });
}

#[test]
fn the_answer_to_an_earlier_stop_does_not_end_a_new_recording() {
    let bench = Bench::new(Options::default());
    block_on(async {
        let (recorder, special) = bench.ready().await;
        recorder.start().await.unwrap();
        for late in [
            &b"*DEV#record#0#0#1084752896#1#0#"[..],
            b"*DEV#record#0#0#1084752896#1#0#7#other.raw#",
        ] {
            bench.note.note(|note| note.notify(late));
        }
        packets(&special, 400).await;
        assert_eq!(recorder.status().await.unwrap().phase, first());

        // Its own name ends it.
        bench.note.note(|note| {
            note.notify(b"*DEV#record#0#0#1084752896#1#0#1#REC00001.raw#");
        });
        event(&recorder, |event| {
            *event == Event::PhaseChanged { phase: Phase::Idle }
        })
        .await;
    });
}

#[test]
fn another_recording_replaces_the_one_that_was_followed() {
    let bench = Bench::new(Options::default());
    block_on(async {
        let (recorder, special) = bench.ready().await;
        recorder.start().await.unwrap();
        bench.note.note(|note| {
            note.notify(b"*DEV#record#1#0#1084752896#0#0#2#REC00002.raw#");
        });
        let second = Phase::Recording {
            id: Some("REC00002.raw".into()),
        };
        event(&recorder, |event| {
            *event
                == Event::PhaseChanged {
                    phase: second.clone(),
                }
        })
        .await;
        while special.next_audio().await.unwrap() != GensparkAudio::Ended {}
    });
}

#[test]
fn a_damaged_notification_is_visible_in_the_live_audio() {
    let bench = Bench::new(Options::default());
    block_on(async {
        let (recorder, special) = bench.ready().await;
        recorder.start().await.unwrap();
        bench.note.note(|note| note.notify(b"*DEV#stream#81#40#"));
        while special.next_audio().await.unwrap() != GensparkAudio::Missed {}
        packets(&special, 2).await;
    });
}

#[test]
fn a_full_storage_ends_the_recording() {
    let bench = Bench::new(Options {
        capacity_kb: 10,
        recordings: vec![Stored::tone("old", 100)],
        ..Options::default()
    });
    block_on(async {
        let (recorder, _) = bench.ready().await;
        recorder.start().await.unwrap();
        event(&recorder, |event| {
            *event == Event::PhaseChanged { phase: Phase::Idle }
        })
        .await;
        assert_eq!(recorder.recordings().await.unwrap().len(), 2);
    });
}

#[test]
fn waiting_for_audio_can_be_cancelled_and_delays_nothing() {
    let bench = Bench::new(Options::default());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let token = CancelToken::new();
        let special = genspark_recorder(recorder.with_cancel(token.clone())).unwrap();
        let waiting = std::thread::spawn(move || block_on(special.next_audio()));
        recorder.status().await.unwrap();
        token.cancel();
        assert_eq!(waiting.join().unwrap(), Err(RecorderError::Cancelled));
        let still_there: Arc<_> = genspark_recorder(recorder.clone()).unwrap();
        recorder.start().await.unwrap();
        packets(&still_there, 2).await;
    });
}
