//! Listing, downloading over Bluetooth, and everything that deletes.

mod common;

use std::{
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

use common::{Bench, event, opus_packets_of};
use futures_lite::future::block_on;
use genspark_simulator::{Action, Options, Pause, Stored, tone};
use recorders_core::{CancelToken, Event, MaintenanceSupport, Phase, RecorderError};
use recorders_genspark::genspark_recorder;

/// Four Bluetooth packets: 4,000 bytes, or two seconds.
fn options() -> Options {
    Options {
        recordings: vec![Stored::tone("one.raw", 100)],
        ..Options::default()
    }
}

fn unfinished(message: &str, after: usize, duration: Option<Duration>) -> Pause {
    Pause {
        message: message.into(),
        after,
        duration,
    }
}

#[test]
fn the_listing_is_newest_first_and_complete() {
    let mut recordings: Vec<_> = (0..60_u64)
        .map(|index| Stored {
            start: 1_700_000_000 + index * 100,
            end: 1_700_000_002 + index * 100,
            ..Stored::tone(&format!("REC{index:05}.raw"), 100)
        })
        .collect();
    recordings.swap(3, 40);
    let bench = Bench::new(Options {
        recordings,
        ..Options::default()
    });
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let listed = recorder.recordings().await.unwrap();
        assert_eq!(listed.len(), 60);
        assert!(listed.is_sorted_by(|a, b| a.started_at > b.started_at));
        let newest = &listed[0];
        assert_eq!(newest.id, "REC00059.raw");
        assert_eq!(newest.bytes, 4000);
        assert_eq!(
            newest.started_at,
            UNIX_EPOCH + Duration::from_secs(1_700_005_900)
        );
        assert_eq!(newest.duration, Some(Duration::from_secs(2)));
        assert_eq!(newest.crc32, Some(crc32fast::hash(&tone(100))));
        // The packet number 0 ends it.
        assert_eq!(
            bench.note.commands("listreq").last().unwrap(),
            "listreq#0#0"
        );
    });
}

#[test]
fn a_recording_without_usable_times_is_listed_but_not_copied() {
    let mut options = options();
    options.recordings[0].end = 1;
    let bench = Bench::new(options);
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let listed = recorder.recordings().await.unwrap();
        assert_eq!((listed[0].id.as_str(), listed[0].bytes), ("one.raw", 0));
        let error = bench.download(&recorder, &listed[0]).await.unwrap_err();
        assert!(
            matches!(error, RecorderError::InvalidData { .. }),
            "{error:?}"
        );
    });
}

#[test]
fn a_listing_that_makes_no_sense_is_an_error() {
    let bench = Bench::new(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        bench.fault(|faults| faults.silent = vec!["getlist"]);
        for bad in [
            &b"*DEV#flist#17000000#2#"[..],
            b"*DEV#flist#5#0#",
            b"*DEV#flist#2#3#",
        ] {
            bench.note.when("getlist", |note| note.notify(bad));
            let error = recorder.recordings().await.unwrap_err();
            assert!(
                matches!(error, RecorderError::InvalidData { .. }),
                "{error:?}"
            );
        }
        bench.fault(|faults| faults.silent.clear());
        // A damaged message before the answer costs nothing.
        bench
            .note
            .clone()
            .when("mem", |note| note.notify(b"*DEV#stream#1#0#x"));
        assert_eq!(recorder.recordings().await.unwrap().len(), 1);
        recorder.status().await.unwrap();
    });
}

#[test]
fn a_download_becomes_a_playable_file() {
    let bench = Bench::new(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let listed = recorder.recordings().await.unwrap();
        let download = bench.download(&recorder, &listed[0]).await.unwrap();
        assert_eq!(opus_packets_of(&download), tone(100));
        assert_eq!(download.network_not_restored(), None);
        assert_eq!(bench.requests("opusfile"), [(0, 1), (0, 2), (0, 3), (0, 4)]);
        assert_eq!(
            bench.note.commands("opusfile").last().unwrap(),
            "opusfile#0#0#0#0#0"
        );
        event(&recorder, |event| {
            matches!(event, Event::DownloadProgress { bytes: 4000, .. })
        })
        .await;

        // An intact copy is not transferred again.
        bench.download(&recorder, &listed[0]).await.unwrap();
        assert_eq!(bench.requests("opusfile").len(), 4);
    });
}

#[test]
fn lost_damaged_and_repeated_packets_are_repaired() {
    let bench = Bench::new(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let listed = recorder.recordings().await.unwrap();
        bench.fault(|faults| {
            faults.ignored_file_requests = 2;
            faults.damaged_file_packets = 1;
            faults.duplicate_file_packets = 2;
        });
        let download = bench.download(&recorder, &listed[0]).await.unwrap();
        assert_eq!(opus_packets_of(&download), tone(100));
        assert_eq!(
            bench.requests("opusfile"),
            [(0, 1), (2, 1), (2, 1), (1, 1), (0, 2), (0, 3), (0, 4)]
        );
    });
}

#[test]
fn a_packet_that_stays_damaged_ends_the_download_but_not_the_connection() {
    let bench = Bench::new(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let listed = recorder.recordings().await.unwrap();
        bench.fault(|faults| faults.damaged_file_packets = 4);
        let error = bench.download(&recorder, &listed[0]).await.unwrap_err();
        assert!(
            matches!(error, RecorderError::InvalidData { .. }),
            "{error:?}"
        );
        assert_eq!(
            bench.note.commands("opusfile").last().unwrap(),
            "opusfile#0#0#0#0#0"
        );
        bench.download(&recorder, &listed[0]).await.unwrap();
    });
}

#[test]
fn a_packet_may_pause_for_almost_five_seconds() {
    for (seconds, requests) in [(2.0, 4), (4.5, 4), (5.5, 5)] {
        let bench = Bench::new(options());
        block_on(async {
            let (recorder, _) = bench.ready().await;
            let listed = recorder.recordings().await.unwrap();
            let pause = Duration::from_secs_f64(seconds);
            bench.fault(|faults| {
                faults.pauses = vec![unfinished("*DEV#opusfile#0#4#2", 300, Some(pause))];
            });
            let download = bench.download(&recorder, &listed[0]).await.unwrap();
            assert_eq!(opus_packets_of(&download), tone(100));
            assert_eq!(bench.requests("opusfile").len(), requests, "{seconds}");
        });
    }
}

#[test]
fn a_packet_that_never_ends_is_asked_for_again() {
    let bench = Bench::new(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let listed = recorder.recordings().await.unwrap();
        bench.fault(|faults| {
            faults.pauses = vec![
                unfinished("*DEV#opusfile#0#4#2", 300, None),
                unfinished("*DEV#listreq#1", 40, None),
            ];
        });
        let download = bench.download(&recorder, &listed[0]).await.unwrap();
        assert_eq!(opus_packets_of(&download), tone(100));
        assert_eq!(
            bench.requests("opusfile"),
            [(0, 1), (0, 2), (2, 2), (0, 3), (0, 4)]
        );
    });
}

#[test]
fn a_cancelled_download_continues_where_it_stopped() {
    let bench = Bench::new(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let listed = recorder.recordings().await.unwrap();
        // Half of the third packet arrived when the caller gives up.
        let token = CancelToken::new();
        let cancellable = recorder.with_cancel(token.clone());
        let pause = Duration::from_secs(4);
        bench.fault(|faults| {
            faults.pauses = vec![unfinished("*DEV#opusfile#0#4#3", 300, Some(pause))];
        });
        bench.note.when("opusfile#0#0#3", move |_| token.cancel());
        let result = bench.download(&cancellable, &listed[0]).await;
        assert_eq!(result.unwrap_err(), RecorderError::Cancelled);
        assert_eq!(bench.files("partial"), 1);
        assert_eq!(
            bench.note.commands("opusfile").last().unwrap(),
            "opusfile#0#0#0#0#0"
        );
        recorder.status().await.unwrap();
        bench.note.note(|note| note.clear_log());
        let download = bench.download(&recorder, &listed[0]).await.unwrap();
        assert_eq!(opus_packets_of(&download), tone(100));
        // The first packet only shows the size of a packet.
        assert_eq!(bench.requests("opusfile"), [(0, 1), (0, 3), (0, 4)]);
        assert_eq!(bench.files("partial"), 0);
    });
}

#[test]
fn a_changed_recording_is_not_copied() {
    let bench = Bench::new(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let listed = recorder.recordings().await.unwrap();
        // The end is the only difference, and the duration keeps it.
        bench.note.note(|note| note.files_mut()[0].end += 1);
        let result = bench.download(&recorder, &listed[0]).await;
        assert_eq!(result.unwrap_err(), RecorderError::RecordingChanged);

        bench.note.note(|note| note.files_mut().clear());
        let result = bench.download(&recorder, &listed[0]).await;
        assert_eq!(result.unwrap_err(), RecorderError::RecordingChanged);
        assert!(bench.requests("opusfile").is_empty());
    });
}

#[test]
fn a_wrong_checksum_of_the_whole_file_starts_over() {
    let bench = Bench::new(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let listed = recorder.recordings().await.unwrap();
        bench.fault(|faults| faults.altered_packets = 1);
        let error = bench.download(&recorder, &listed[0]).await.unwrap_err();
        assert!(
            matches!(error, RecorderError::InvalidData { .. }),
            "{error:?}"
        );
        assert_eq!((bench.files("partial"), bench.files("opus")), (0, 0));
        let download = bench.download(&recorder, &listed[0]).await.unwrap();
        assert_eq!(opus_packets_of(&download), tone(100));
    });
}

#[test]
fn without_a_checksum_the_whole_file_is_compared_on_resume() {
    let bench = Bench::new(Options {
        lists_crc: false,
        ..options()
    });
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let listed = recorder.recordings().await.unwrap();
        assert_eq!(listed[0].crc32, None);
        // The fourth packet never arrives intact.
        let lost = || unfinished("*DEV#opusfile#0#4#4", 300, None);
        let damaged = |bench: &Bench| {
            bench.fault(|faults| faults.pauses = (0..4).map(|_| lost()).collect());
        };
        damaged(&bench);
        let error = bench.download(&recorder, &listed[0]).await.unwrap_err();
        assert_eq!(error, RecorderError::NoReply);

        let recorder = bench.connected().await;
        bench.note.note(|note| note.clear_log());
        let download = bench.download(&recorder, &listed[0]).await.unwrap();
        assert_eq!(opus_packets_of(&download), tone(100));
        assert_eq!(bench.requests("opusfile"), [(0, 1), (0, 2), (0, 3), (0, 4)]);
    });
}

#[test]
fn without_a_checksum_damage_shows_in_the_audio_or_the_overlap() {
    let without_crc = |bytes: Vec<u8>| Options {
        lists_crc: false,
        recordings: vec![Stored {
            bytes: bytes.into(),
            ..Stored::tone("one.raw", 100)
        }],
        ..Options::default()
    };
    // A packet of 20 ms became one of another length.
    let mut bytes = tone(100);
    bytes[40 * 60] = 0;
    let bench = Bench::new(without_crc(bytes));
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let listed = recorder.recordings().await.unwrap();
        let error = bench.download(&recorder, &listed[0]).await.unwrap_err();
        assert!(
            matches!(error, RecorderError::InvalidData { .. }),
            "{error:?}"
        );
        assert_eq!((bench.files("partial"), bench.files("opus")), (0, 0));
    });

    // What an earlier attempt kept is not what the recorder has.
    let bench = Bench::new(without_crc(tone(100)));
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let listed = recorder.recordings().await.unwrap();
        bench.fault(|faults| {
            faults.altered_packets = 1;
            let lost = || unfinished("*DEV#opusfile#0#4#4", 300, None);
            faults.pauses = (0..4).map(|_| lost()).collect();
        });
        let result = bench.download(&recorder, &listed[0]).await;
        assert_eq!(result.unwrap_err(), RecorderError::NoReply);
        let recorder = bench.connected().await;
        let error = bench.download(&recorder, &listed[0]).await.unwrap_err();
        assert!(
            matches!(error, RecorderError::InvalidData { .. }),
            "{error:?}"
        );
        let download = bench.download(&recorder, &listed[0]).await.unwrap();
        assert_eq!(opus_packets_of(&download), tone(100));
    });
}

#[test]
fn an_unknown_format_with_a_right_checksum_is_kept_as_it_is() {
    let bytes: Vec<u8> = (0..3000).map(|index| (index * 7) as u8).collect();
    let bench = Bench::new(Options {
        recordings: vec![Stored {
            bytes: bytes.clone().into(),
            ..Stored::tone("one.raw", 100)
        }],
        ..Options::default()
    });
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let listed = recorder.recordings().await.unwrap();
        let download = bench.download(&recorder, &listed[0]).await.unwrap();
        let path = download.copy().path();
        assert!(path.ends_with(".raw"), "{path}");
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    });
}

#[test]
fn the_button_ends_a_download() {
    let bench = Bench::new(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let listed = recorder.recordings().await.unwrap();
        bench
            .note
            .when("opusfile#0#0#2", |note| note.press(Action::Start));
        let result = bench.download(&recorder, &listed[0]).await;
        assert_eq!(result.unwrap_err(), RecorderError::Busy);
        assert_eq!(
            bench.note.commands("opusfile").last().unwrap(),
            "opusfile#0#0#0#0#0"
        );
        event(&recorder, |event| {
            matches!(
                event,
                Event::PhaseChanged {
                    phase: Phase::Recording { .. }
                }
            )
        })
        .await;
        recorder.stop().await.unwrap();
        bench.download(&recorder, &listed[0]).await.unwrap();
    });
}

#[test]
fn a_deletion_is_confirmed_by_the_next_listing() {
    let bench = Bench::new(Options {
        recordings: vec![Stored::tone("one.raw", 100), Stored::tone("two.raw", 50)],
        ..Options::default()
    });
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let listed = recorder.recordings().await.unwrap();
        let two = listed
            .iter()
            .find(|recording| recording.id == "two.raw")
            .unwrap();
        let copy = bench.download(&recorder, two).await.unwrap().copy();
        recorder.delete(copy.clone()).await.unwrap();
        assert_eq!(bench.note.commands("delfile"), ["delfile#1#two.raw"]);
        let left = recorder.recordings().await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, "one.raw");
        // It is gone already.
        recorder.delete(copy).await.unwrap();
    });
}

#[test]
fn a_deletion_without_an_answer_has_an_unknown_outcome() {
    for loses_link in [false, true] {
        let bench = Bench::new(options());
        block_on(async {
            let (recorder, _) = bench.ready().await;
            let listed = recorder.recordings().await.unwrap();
            let copy = bench.download(&recorder, &listed[0]).await.unwrap().copy();
            bench.fault(|faults| {
                faults.silent = vec!["delfile"];
                faults.drops_link_at = loses_link.then_some("delfile");
            });
            let error = recorder.delete(copy).await.unwrap_err();
            assert_eq!(error, RecorderError::UnknownOutcome);
            assert_eq!(bench.note.commands("delfile").len(), 1);
        });
    }
}

#[test]
fn a_name_that_no_command_can_carry_is_not_deleted() {
    let mut options = options();
    options.recordings[0].name = "one #1.raw".into();
    let bench = Bench::new(options);
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let listed = recorder.recordings().await.unwrap();
        let copy = bench.download(&recorder, &listed[0]).await.unwrap().copy();
        let error = recorder.delete(copy).await.unwrap_err();
        assert!(matches!(error, RecorderError::Refused { .. }), "{error:?}");
        assert!(bench.note.commands("delfile").is_empty());
        recorder.status().await.unwrap();
    });
}

#[test]
fn formatting_deletes_everything_once() {
    use MaintenanceSupport::{RequiresIdle, Unsupported};

    let bench = Bench::new(options());
    block_on(async {
        let (recorder, special) = bench.ready().await;
        let caps = special.maintenance_capabilities().await.unwrap();
        assert_eq!(caps.format_storage, RequiresIdle);
        assert_eq!(caps.reset_find_my, Unsupported);
        assert_eq!(caps.grant_access, Unsupported);
        assert_eq!(caps.revoke_access, Unsupported);
        recorder.start().await.unwrap();
        assert_eq!(
            special.format_storage_and_delete_all_recordings().await,
            Err(RecorderError::Busy)
        );
        assert!(bench.note.commands("format").is_empty());
        recorder.stop().await.unwrap();
        special
            .format_storage_and_delete_all_recordings()
            .await
            .unwrap();
        assert!(recorder.recordings().await.unwrap().is_empty());

        // A refusal is not an unknown outcome.
        bench.fault(|faults| faults.silent = vec!["format"]);
        bench
            .note
            .when("format", |note| note.notify(b"*DEV#fmtret#1#"));
        let result = special.format_storage_and_delete_all_recordings().await;
        assert!(
            matches!(result, Err(RecorderError::Refused { .. })),
            "{result:?}"
        );
        recorder.status().await.unwrap();
    });
}

#[test]
fn a_destructive_command_is_never_repeated() {
    for command in ["format", "unbound", "default"] {
        let bench = Bench::new(Options::default());
        block_on(async {
            let (_recorder, special) = bench.ready().await;
            bench.fault(|faults| faults.silent = vec![command]);
            let result = match command {
                "format" => special.format_storage_and_delete_all_recordings().await,
                "unbound" => special.unbind_from_its_owner().await,
                _ => special.erase_everything_and_factory_reset().await,
            };
            assert_eq!(result, Err(RecorderError::UnknownOutcome), "{command}");
            assert_eq!(bench.note.commands(command).len(), 1);
        });
    }
}

#[test]
fn unbinding_and_resetting_need_an_empty_recorder_and_end_the_connection() {
    use MaintenanceSupport::RequiresRegisteredIdleAndEmpty;

    let bench = Bench::new(options());
    block_on(async {
        let (recorder, special) = bench.ready().await;
        let caps = special.maintenance_capabilities().await.unwrap();
        assert_eq!(caps.unbind_ownership, RequiresRegisteredIdleAndEmpty);
        assert_eq!(caps.factory_reset, RequiresRegisteredIdleAndEmpty);
        recorder.start().await.unwrap();
        assert_eq!(
            special.unbind_from_its_owner().await,
            Err(RecorderError::Busy)
        );
        assert_eq!(
            special.erase_everything_and_factory_reset().await,
            Err(RecorderError::Busy)
        );
        recorder.stop().await.unwrap();
        for result in [
            special.unbind_from_its_owner().await,
            special.erase_everything_and_factory_reset().await,
        ] {
            assert!(
                matches!(result, Err(RecorderError::Refused { .. })),
                "{result:?}"
            );
        }
        assert!(bench.note.commands("unbound").is_empty());
        assert!(bench.note.commands("default").is_empty());
        bench.note.note(|note| note.files_mut().clear());
        special.unbind_from_its_owner().await.unwrap();
        assert!(!bench.note.note(|note| note.is_registered()));
        assert!(matches!(
            recorder.status().await,
            Err(RecorderError::Disconnected { .. })
        ));
        assert!(bench.note.commands("default").is_empty());

        let policy = recorders_core::IfUnregistered::ConnectAnyway;
        let recorder = bench.connect(policy).await.unwrap();
        let special = genspark_recorder(recorder.clone()).unwrap();
        assert_eq!(
            special.erase_everything_and_factory_reset().await,
            Err(RecorderError::NotRegistered)
        );
        assert!(bench.note.commands("default").is_empty());
        recorder.disconnect().await;
        let policy = recorders_core::IfUnregistered::Register;
        let recorder = bench.connect(policy).await.unwrap();
        let special: Arc<_> = genspark_recorder(recorder).unwrap();
        special.erase_everything_and_factory_reset().await.unwrap();
        assert!(!bench.note.note(|note| note.is_registered()));
    });
}

#[test]
fn unbinding_and_factory_reset_are_only_supported_on_sku_602_with_protocol_24() {
    use MaintenanceSupport::{RequiresIdle, Unsupported};

    for (sku, protocol) in [(*b"601", 24), (*b"602", 23), (*b"602", 25)] {
        let bench = Bench::new(Options {
            sku,
            protocol,
            ..Options::default()
        });
        block_on(async {
            let (_, special) = bench.ready().await;
            let caps = special.maintenance_capabilities().await.unwrap();
            assert_eq!(caps.unbind_ownership, Unsupported);
            assert_eq!(caps.factory_reset, Unsupported);
            assert_eq!(caps.format_storage, RequiresIdle);
            for result in [
                special.unbind_from_its_owner().await,
                special.erase_everything_and_factory_reset().await,
            ] {
                assert!(matches!(result, Err(RecorderError::Unsupported { .. })));
            }
            assert!(bench.note.commands("unbound").is_empty());
            assert!(bench.note.commands("default").is_empty());
        });
    }
}
