//! Finding, authenticating, and registering a recorder.

mod common;

use std::time::Duration;

use common::Bench;
use futures_lite::future::block_on;
use genspark_simulator::{Action, Entry, Keys, Options, Pause};
use recorders_core::{Event, IfUnregistered, Phase, RecorderError};
use recorders_genspark::{GensparkCredentials, genspark_driver, genspark_recorder};

fn unregistered() -> Options {
    Options {
        registered: false,
        ..Options::default()
    }
}

#[test]
fn malformed_credentials_are_rejected_and_never_printed() {
    let aes = "00112233445566778899aabbccddeeff";
    for (owner, app, aes) in [
        (" ", "0123456789abcdef", aes),
        ("owner", "0123456789abcde", aes),
        ("owner", "0123456789abcde\n", aes),
        (
            "owner",
            "0123456789abcdef",
            "00112233445566778899aabbccddee",
        ),
        (
            "owner",
            "0123456789abcdef",
            "+0112233445566778899aabbccddeeff",
        ),
    ] {
        let credentials = GensparkCredentials::new(owner.into(), app.into(), aes.into());
        assert!(matches!(
            genspark_driver(credentials.clone()),
            Err(RecorderError::InvalidInput { .. })
        ));
        assert_eq!(format!("{credentials:?}"), "GensparkCredentials { .. }");
    }
}

#[test]
fn connecting_authenticates_and_reads_the_status() {
    let bench = Bench::new(Options {
        capacity_kb: 2048,
        ..Options::default()
    });
    block_on(async {
        let found = bench.client.discover(Duration::from_secs(1)).await.unwrap();
        assert_eq!(found[0].model, "SecondBrain Note");
        assert_eq!(found[0].serial, "02:00:00:00:00:01");
        assert_eq!(found[0].registered, Some(true));

        let recorder = bench.connected().await;
        assert_eq!(
            bench.note.commands("")[..5],
            [
                "switch",
                "appkey",
                "algkey",
                &bench.note.commands("rtc")[0],
                "ostype#0"
            ]
        );
        let status = recorder.status().await.unwrap();
        assert_eq!(status.name.as_deref(), Some("EMU-0001"));
        assert_eq!(status.battery.unwrap().percent, 87);
        // The recorder first says that it has no storage at all.
        let storage = status.storage.unwrap();
        assert_eq!(
            (storage.free_bytes, storage.total_bytes),
            (1 << 21, 1 << 21)
        );
        assert_eq!(status.phase, Phase::Idle);

        let special = genspark_recorder(recorder.clone()).unwrap();
        assert_eq!(special.owner_id().await.unwrap(), "owner");
        recorder.disconnect().await;
        assert!(!bench.note.note(|note| note.is_connected()));
        assert!(matches!(
            special.next_audio().await,
            Err(RecorderError::Disconnected { .. })
        ));
    });
}

#[test]
fn notifications_can_be_split_and_merged_anywhere() {
    for (piece, merge) in [
        (Some(1), None),
        (Some(7), None),
        (None, Some(500)),
        (Some(20), Some(90)),
    ] {
        let bench = Bench::new(Options {
            recordings: vec![genspark_simulator::Stored::tone("one", 100)],
            ..Options::default()
        });
        bench
            .note
            .network(|network| (network.piece, network.merge) = (piece, merge));
        block_on(async {
            let recorder = bench.connected().await;
            let recordings = recorder.recordings().await.unwrap();
            let download = bench.download(&recorder, &recordings[0]).await.unwrap();
            let bytes = common::opus_packets_of(&download);
            assert_eq!(bytes, genspark_simulator::tone(100), "{piece:?} {merge:?}");
        });
    }
}

#[test]
fn a_wrong_key_is_not_tried_again() {
    let bench = Bench::new(Options {
        keys: Keys {
            aes: [9; 16],
            ..Keys::default()
        },
        ..Options::default()
    });
    let error = block_on(bench.connect(IfUnregistered::Fail)).unwrap_err();
    assert_eq!(error, RecorderError::Unauthorized);
    assert_eq!(bench.note.connects(), 1);
    assert!(!bench.note.note(|note| note.is_connected()));
}

#[test]
fn the_owner_policy_decides_about_an_unregistered_recorder() {
    let bench = Bench::new(unregistered());
    block_on(async {
        assert_eq!(
            bench.connect(IfUnregistered::Fail).await.unwrap_err(),
            RecorderError::NotRegistered
        );
        assert_eq!(bench.note.connects(), 0);

        let recorder = bench.connect(IfUnregistered::ConnectAnyway).await.unwrap();
        assert!(recorder.recordings().await.unwrap().is_empty());
        assert_eq!(recorder.start().await, Err(RecorderError::NotRegistered));
        assert!(!bench.note.note(|note| note.is_registered()));
        recorder.disconnect().await;

        let recorder = bench.connect(IfUnregistered::Register).await.unwrap();
        assert!(bench.note.note(|note| note.is_registered()));
        assert!(matches!(
            recorder.start().await,
            Ok(Phase::Recording { .. })
        ));
    });
    let bench = Bench::new(Options::default());
    block_on(bench.connect(IfUnregistered::Register)).unwrap();
    assert!(bench.note.commands("bound").is_empty());
}

#[test]
fn a_missing_answer_to_the_registration_is_an_error() {
    let bench = Bench::new(unregistered());
    bench.fault(|faults| faults.silent = vec!["bound"]);
    let error = block_on(bench.connect(IfUnregistered::Register)).unwrap_err();
    assert_eq!(error, RecorderError::NoReply);
}

#[test]
fn a_failed_attempt_is_repeated_twice() {
    let bench = Bench::new(Options::default());
    bench.note.network(|network| network.failed_connects = 2);
    let start = bench.clock.now();
    block_on(bench.connect(IfUnregistered::Fail)).unwrap();
    assert_eq!(bench.note.connects(), 3);
    assert!(bench.clock.now() - start >= Duration::from_secs(6));

    let bench = Bench::new(Options::default());
    bench.fault(|faults| faults.silent = vec!["appkey"]);
    let error = block_on(bench.connect(IfUnregistered::Fail)).unwrap_err();
    assert_eq!(error, RecorderError::NoReply);
    assert_eq!(bench.note.connects(), 3);
}

#[test]
fn the_key_has_to_fit_in_one_write() {
    let bench = Bench::new(Options {
        max_write: 44,
        ..Options::default()
    });
    let error = block_on(bench.connect(IfUnregistered::Fail)).unwrap_err();
    assert!(matches!(error, RecorderError::Unsupported { .. }));
    assert!(bench.note.commands("").is_empty());
}

#[test]
fn a_running_recording_survives_a_lost_link() {
    let bench = Bench::new(Options::default());
    block_on(async {
        let recorder = bench.connected().await;
        let phase = recorder.start().await.unwrap();
        bench.note.note(|note| note.disconnect());
        let lost = loop {
            if let Err(error) = recorder.next_event().await {
                break error;
            }
        };
        assert!(matches!(lost, RecorderError::Disconnected { .. }));

        let recorder = bench.connected().await;
        assert_eq!(
            recorder.next_event().await.unwrap(),
            Event::PhaseChanged {
                phase: phase.clone()
            }
        );
        assert_eq!(recorder.status().await.unwrap().phase, phase);
        assert_eq!(recorder.stop().await.unwrap(), Phase::Idle);
        let Phase::Recording { id: Some(id) } = phase else {
            panic!("{phase:?}");
        };
        assert_eq!(recorder.recordings().await.unwrap()[0].id, id);
        recorder.disconnect().await;

        // The same for one that is paused.
        let recorder = bench.connected().await;
        recorder.start().await.unwrap();
        recorder.pause().await.unwrap();
        recorder.disconnect().await;
        let recorder = bench.connected().await;
        let phase = recorder.status().await.unwrap().phase;
        assert!(matches!(phase, Phase::Paused { id: Some(_) }), "{phase:?}");
        assert!(matches!(
            recorder.resume().await,
            Ok(Phase::Recording { .. })
        ));
    });
    let started = bench.note.note(|note| {
        note.log()
            .filter(|entry| {
                matches!(
                    entry,
                    Entry::Recording {
                        action: Action::Start,
                        ..
                    }
                )
            })
            .count()
    });
    assert_eq!(started, 2);
}

#[test]
fn a_running_recording_is_known_as_soon_as_the_connection_is() {
    let bench = Bench::new(Options::default());
    bench.note.press(Action::Start);
    // The recorder announces it a second after it accepted the key.
    bench.fault(|faults| {
        faults.pauses = vec![Pause {
            message: "*DEV#record#1".into(),
            after: 0,
            duration: Some(Duration::from_secs(1)),
        }];
    });
    block_on(async {
        let recorder = bench.connected().await;
        recorder.stop().await.unwrap();
        assert_eq!(
            bench
                .note
                .note(|note| note.active_file().map(str::to_owned)),
            None
        );
    });
}

#[test]
fn a_changed_battery_level_is_an_event() {
    let bench = Bench::new(Options::default());
    block_on(async {
        let recorder = bench.connected().await;
        bench.note.note(|note| note.battery = 12);
        match recorder.next_event().await.unwrap() {
            Event::BatteryChanged { battery } => assert_eq!(battery.percent, 12),
            other => panic!("{other:?}"),
        }
        // This is not an empty battery.
        bench.note.note(|note| note.battery = 255);
        assert_eq!(recorder.status().await.unwrap().battery, None);
    });
}
