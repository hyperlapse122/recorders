//! Lost and late messages, against a simulated recorder.

mod common;

use std::time::Duration;

use common::Bench;
use futures_lite::future::block_on;
use genspark_simulator::{Action, Entry, Note, Options, Pause, tone};
use recorders_core::{Phase, RecorderError};

/// Live audio of two packets, as the recorder sends it.
fn audio() -> Vec<u8> {
    [&b"*DEV#stream#80#40#"[..], &tone(2)].concat()
}

/// Whether the recorder ever did `action`.
fn did(note: &Note, action: Action) -> bool {
    note.log()
        .any(|entry| matches!(entry, Entry::Recording { action: done, .. } if *done == action))
}

fn lost(message: &str) -> Pause {
    Pause {
        message: message.into(),
        after: 0,
        duration: None,
    }
}

/// "Audio can still arrive after a pause or a stop", and "the recorder
/// sometimes does not hear a command". Together: the audio of the take before
/// the pause is taken as proof that the resume worked.
#[test]
fn late_audio_is_not_proof_that_a_resume_was_heard() {
    let bench = Bench::new(Options::default());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        recorder.start().await.unwrap();
        recorder.pause().await.unwrap();
        bench.note.note(|note| note.clear_log());

        bench.fault(|faults| faults.ignored_record_commands = 100);
        // Audio from before the pause that was still on its way.
        bench.note.when("record#3", |note| note.notify(&audio()));
        let result = recorder.resume().await;

        let resumed = bench.note.note(|note| did(note, Action::Resume));
        assert!(!resumed, "the simulator resumed after all");
        assert!(
            result.is_err(),
            "resume() returned {result:?}, but the recorder is still paused"
        );
    });
}

/// The same after a stop: the audio of the recording before is taken as proof
/// that a new one started.
#[test]
fn late_audio_is_not_proof_that_a_start_was_heard() {
    let bench = Bench::new(Options::default());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        recorder.start().await.unwrap();
        recorder.stop().await.unwrap();
        bench.note.note(|note| note.clear_log());

        bench.fault(|faults| faults.ignored_record_commands = 100);
        bench.note.when("record#1", |note| note.notify(&audio()));
        let result = recorder.start().await;

        let active = bench
            .note
            .note(|note| note.active_file().map(str::to_owned));
        assert_eq!(active, None, "the simulator started after all");
        assert!(
            result.is_err(),
            "start() returned {result:?}, but the recorder records nothing"
        );
    });
}

/// The recorder announces a running recording once after the key. When that
/// one message is lost, its live audio still arrives.
#[test]
fn a_recording_whose_announcement_was_lost_is_not_idle() {
    let bench = Bench::new(Options::default());
    bench.note.press(Action::Start);
    bench.fault(|faults| faults.pauses = vec![lost("*DEV#record#1")]);
    block_on(async {
        let recorder = bench.connected().await;
        // Two seconds of live audio reach the driver.
        bench
            .clock
            .sleep_until(bench.clock.now() + Duration::from_secs(2))
            .await;
        let phase = recorder.status().await.unwrap().phase;
        let active = bench
            .note
            .note(|note| note.active_file().map(str::to_owned));
        assert_eq!(active.as_deref(), Some("REC00001.raw"));
        assert!(
            matches!(phase, Phase::Recording { .. }),
            "status() says {phase:?} while {active:?} is recorded and its audio arrives"
        );
    });
}

/// The same when the button's message is lost: the recorder starts alone after
/// a second.
#[test]
fn a_recording_whose_button_press_was_lost_is_not_idle() {
    let bench = Bench::new(Options::default());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        bench.fault(|faults| faults.pauses = vec![lost("*DEV#devrec#1")]);
        bench.note.press(Action::Start);
        bench
            .clock
            .sleep_until(bench.clock.now() + Duration::from_secs(4))
            .await;
        let phase = recorder.status().await.unwrap().phase;
        let active = bench
            .note
            .note(|note| note.active_file().map(str::to_owned));
        assert_eq!(active.as_deref(), Some("REC00001.raw"));
        assert!(
            matches!(phase, Phase::Recording { .. }),
            "status() says {phase:?} while {active:?} is recorded and its audio arrives"
        );
    });
}

/// In that state, a question that the recorder does not answer during a
/// recording never ends when notifications arrive in pieces, because every
/// piece of audio moves the deadline. A command cannot be cancelled, so the
/// connection is stuck until the application disconnects.
#[test]
fn a_command_ends_while_unexpected_audio_arrives() {
    for piece in [None, Some(20)] {
        let bench = Bench::new(Options::default());
        bench.note.press(Action::Start);
        bench.fault(|faults| {
            faults.pauses = vec![lost("*DEV#record#1")];
            // "The recorder does not serve files during a recording."
            faults.silent = vec!["getlist"];
        });
        bench.note.network(|network| network.piece = piece);
        let recorder = block_on(bench.connected());
        let started = bench.clock.now();
        let (sender, receiver) = std::sync::mpsc::channel();
        let asking = recorder.clone();
        std::thread::spawn(move || sender.send(block_on(asking.recordings())));
        // Simulated time runs as fast as the computer allows.
        let listed = receiver.recv_timeout(Duration::from_secs(5)).ok();
        let waited = bench.clock.now() - started;
        block_on(recorder.disconnect());
        assert!(
            matches!(
                listed,
                Some(Err(RecorderError::Busy | RecorderError::NoReply))
            ),
            "pieces of {piece:?}: recordings() gave {listed:?} after {waited:?} of \
             simulated time; four tries of 3 s are 12 s"
        );
    }
}

/// A pause of more than 100 ms at the wrong place in the answer to a start.
/// Pauses of 1.6 s were measured on a weak link.
#[test]
fn a_pause_in_the_answer_to_a_start_does_not_cost_the_file_name() {
    let bench = Bench::new(Options::default());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        bench.fault(|faults| {
            faults.pauses = vec![Pause {
                message: "*DEV#record#1".into(),
                after: "*DEV#record#1#0#1084752896#1#0#".len(),
                duration: Some(Duration::from_millis(300)),
            }];
        });
        let phase = recorder.start().await.unwrap();
        // Let the rest of the answer arrive.
        bench
            .clock
            .sleep_until(bench.clock.now() + Duration::from_secs(2))
            .await;
        let later = recorder.status().await.unwrap().phase;
        let named = Phase::Recording {
            id: Some("REC00001.raw".into()),
        };
        assert_eq!((phase, later), (named.clone(), named));
    });
}
