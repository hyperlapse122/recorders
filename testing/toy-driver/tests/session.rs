//! The behavior that `recorders-core` promises, over a simulated recorder.

mod common;

use std::{fs, sync::atomic::Ordering, time::Duration};

use async_io::block_on;
use common::{Bench, event, first};
use futures_lite::future::{or, zip};
use recorders_core::{
    CancelToken, Clock, Event, HotspotAccess, IfUnregistered, Phase, RecorderError,
};
use toy_driver::toy_recorder;

fn is_disconnected<T>(result: &Result<T, RecorderError>) -> bool {
    matches!(result, Err(RecorderError::Disconnected { .. }))
}

fn is_progress(event: &Event) -> bool {
    matches!(event, Event::DownloadProgress { .. })
}

#[test]
fn common_calls_work_on_simulated_time() {
    let (bench, _) = Bench::simulated_time(true);
    block_on(async {
        let recorder = bench.connected().await;
        assert_eq!(recorder.serial(), "SN0042");
        let status = recorder.status().await.unwrap();
        assert_eq!(status.battery.unwrap().percent, 87);
        let id = Some("r9".to_owned());
        assert_eq!(recorder.start().await, Ok(Phase::Recording { id }));
        assert_eq!(recorder.stop().await, Ok(Phase::Idle));

        let copy = bench.copy(&recorder).await;
        assert_eq!(fs::metadata(copy.path()).unwrap().len(), 100_000);
        recorder.delete(copy.clone()).await.unwrap();
        assert_eq!(recorder.recordings().await.unwrap().len(), 2);
        // Deleting again is harmless.
        recorder.delete(copy).await.unwrap();
        assert_eq!(bench.sent("DELETE"), ["DELETE r1"]);

        let toy = toy_recorder(recorder).unwrap();
        toy.set_light(true).await.unwrap();
        assert!(bench.sim().light());
    });
}

#[test]
fn the_button_reports_a_recording_without_a_name() {
    let (bench, _) = Bench::simulated_time(true);
    block_on(async {
        let recorder = bench.connected().await;
        let waiting = event(&recorder, |_| true);
        let (event, ()) = zip(waiting, async { bench.platform.press_button() }).await;
        let phase = Phase::Recording { id: None };
        assert_eq!(event, Event::PhaseChanged { phase });
    });
}

#[test]
fn an_unregistered_recorder_follows_the_policy() {
    let (bench, _) = Bench::simulated_time(false);
    block_on(async {
        let refused = bench.connect(IfUnregistered::Fail).await;
        assert_eq!(refused.unwrap_err(), RecorderError::NotRegistered);
        let guest = bench.connect(IfUnregistered::ConnectAnyway).await.unwrap();
        guest.disconnect().await;
        assert!(bench.sent("REGISTER").is_empty());
        bench.connect(IfUnregistered::Register).await.unwrap();
        assert_eq!(bench.sent("REGISTER").len(), 1);
    });
}

#[test]
fn a_link_that_never_opens_is_retried_and_then_given_up() {
    let (bench, clock) = Bench::simulated_time(true);
    bench.platform.never_connects.store(true, Ordering::SeqCst);
    let result = block_on(bench.connect(IfUnregistered::Fail));
    assert_eq!(result.unwrap_err(), RecorderError::NoReply);
    // Three attempts of 15 seconds, and pauses of 2 and 4 seconds.
    assert_eq!(clock.now(), Duration::from_secs(51));
}

#[test]
fn cancelling_a_connect_closes_the_link() {
    let bench = Bench::real_time(false);
    block_on(async {
        bench.platform.hold("WELCOME", 0);
        let cancel = CancelToken::new();
        let found = bench.client.discover(Duration::ZERO).await.unwrap();
        let client = bench.client.with_cancel(cancel.clone());
        let connect = client.connect(found[0].clone(), IfUnregistered::Fail);
        let (result, ()) = zip(connect, async {
            bench.platform.holding().await;
            cancel.cancel();
        })
        .await;
        assert_eq!(result.unwrap_err(), RecorderError::Cancelled);
        assert!(!bench.sim().is_connected());
    });
}

#[test]
fn a_dropped_command_finishes_and_keeps_its_reply_from_the_next_one() {
    let bench = Bench::real_time(false);
    block_on(async {
        let recorder = bench.connected().await;
        bench.platform.hold("PHASE", 0);
        bench.drop_while_holding(recorder.status()).await;
        let (recordings, ()) = zip(recorder.recordings(), async {
            bench.platform.release();
        })
        .await;
        assert_eq!(recordings.unwrap().len(), 3);
    });
}

#[test]
fn a_dropped_download_resumes_on_the_same_connection() {
    let bench = Bench::real_time(false);
    block_on(async {
        let recorder = bench.connected().await;
        let recording = first(&recorder).await;
        bench.platform.hold("DATA", 20);
        bench
            .drop_while_holding(recorder.download(recording, bench.path()))
            .await;
        // Not `Busy`: the cancelled download only has to wind down.
        let (status, ()) = zip(recorder.status(), async { bench.platform.release() }).await;
        assert_eq!(status.unwrap().phase, Phase::Idle);
        assert_eq!(bench.sent("STOP").len(), 1);

        bench.copy(&recorder).await;
        let requests = bench.sent("GET");
        assert_eq!(requests.len(), 2);
        assert_ne!(requests[1], "GET r1 0");
        assert_eq!(bench.sent("HELLO").len(), 1);
    });
}

#[test]
fn a_download_makes_commands_busy_but_not_events() {
    let bench = Bench::real_time(false);
    block_on(async {
        let recorder = bench.connected().await;
        let recording = first(&recorder).await;
        bench.platform.hold("DATA", 5);
        let cancel = CancelToken::new();
        let cancellable = recorder.with_cancel(cancel.clone());
        let download = cancellable.download(recording, bench.path());
        let (result, ()) = zip(download, async {
            bench.platform.holding().await;
            assert!(is_progress(&event(&recorder, |_| true).await));
            assert_eq!(recorder.status().await, Err(RecorderError::Busy));
            cancel.cancel();
            bench.platform.release();
        })
        .await;
        assert_eq!(result.unwrap_err(), RecorderError::Cancelled);
        recorder.status().await.unwrap();
    });
}

#[test]
fn disconnecting_ends_a_download_and_frees_the_link() {
    let bench = Bench::real_time(false);
    block_on(async {
        let recorder = bench.connected().await;
        let recording = first(&recorder).await;
        bench.platform.hold("DATA", 5);
        let download = recorder.download(recording, bench.path());
        let (result, ()) = zip(download, async {
            bench.platform.holding().await;
            let disconnect = recorder.disconnect();
            zip(disconnect, async { bench.platform.release() }).await;
            assert!(!bench.sim().is_connected());
        })
        .await;
        assert!(is_disconnected(&result));
        assert!(is_disconnected(&recorder.status().await));

        let again = bench.connected().await;
        bench.copy(&again).await;
        assert_ne!(bench.sent("GET").last().unwrap(), "GET r1 0");
    });
}

#[test]
fn a_dropped_delete_that_was_sent_is_still_confirmed() {
    let bench = Bench::real_time(false);
    block_on(async {
        let recorder = bench.connected().await;
        let copy = bench.copy(&recorder).await;
        bench.platform.hold("DELETED", 0);
        bench.drop_while_holding(recorder.delete(copy)).await;
        bench.platform.release();
        let deleted = event(&recorder, |event| matches!(event, Event::Deleted { .. })).await;
        assert_eq!(deleted, Event::Deleted { id: "r1".into() });
        assert_eq!(recorder.recordings().await.unwrap().len(), 2);
    });
}

#[test]
fn disconnecting_waits_for_a_delete_that_was_sent() {
    let bench = Bench::real_time(false);
    block_on(async {
        let recorder = bench.connected().await;
        let copy = bench.copy(&recorder).await;
        bench.platform.hold("DELETED", 0);
        let (deleted, ()) = zip(recorder.delete(copy), async {
            bench.platform.holding().await;
            zip(recorder.disconnect(), async { bench.platform.release() }).await;
        })
        .await;
        assert_eq!(deleted, Ok(()));
    });
}

#[test]
fn a_delete_dropped_in_the_queue_is_never_sent() {
    let bench = Bench::real_time(false);
    block_on(async {
        let recorder = bench.connected().await;
        let copy = bench.copy(&recorder).await;
        bench.platform.hold("PHASE", 0);
        let (status, ()) = zip(recorder.status(), async {
            bench.drop_while_holding(recorder.delete(copy)).await;
            bench.platform.release();
        })
        .await;
        status.unwrap();
        assert_eq!(recorder.recordings().await.unwrap().len(), 3);
        assert!(bench.sent("DELETE").is_empty());
    });
}

#[test]
fn a_lost_delete_reply_is_an_unknown_outcome() {
    let (bench, _) = Bench::simulated_time(true);
    block_on(async {
        let recorder = bench.connected().await;
        let copy = bench.copy(&recorder).await;
        bench.sim().lose_delete_reply();
        let outcome = recorder.delete(copy.clone()).await;
        assert_eq!(outcome, Err(RecorderError::UnknownOutcome));
        assert!(is_disconnected(&recorder.status().await));

        let again = bench.connected().await;
        again.delete(copy).await.unwrap();
        assert_eq!(bench.sent("DELETE").len(), 1);
    });
}

#[test]
fn a_changed_local_copy_does_not_permit_a_delete() {
    let (bench, _) = Bench::simulated_time(true);
    block_on(async {
        let recorder = bench.connected().await;
        let copy = bench.copy(&recorder).await;
        let mut data = fs::read(copy.path()).unwrap();
        data[7] ^= 1;
        fs::write(copy.path(), &data).unwrap();
        let changed = recorder.delete(copy.clone()).await;
        assert_eq!(changed, Err(RecorderError::CopyChanged));
        fs::remove_file(copy.path()).unwrap();
        let missing = recorder.delete(copy).await;
        assert_eq!(missing, Err(RecorderError::CopyChanged));
        assert!(bench.sent("DELETE").is_empty());
    });
}

#[test]
fn a_wifi_download_reports_a_network_that_was_not_restored() {
    let bench = Bench::real_time(true);
    bench.platform.leave_fails.store(true, Ordering::SeqCst);
    block_on(async {
        let recorder = bench.connected().await;
        let recording = first(&recorder).await;
        let download = recorder.download(recording, bench.path()).await;
        let reason = download.unwrap().network_not_restored().unwrap();
        assert!(reason.contains("home network is gone"));
        assert_eq!(bench.sent("TCP"), ["TCP GET r1 0"]);
        assert!(bench.sent("GET").is_empty());
        // The Bluetooth session came back after the handoff.
        recorder.status().await.unwrap();
    });
}

#[test]
fn a_dropped_wifi_download_restores_the_network_and_resumes() {
    let bench = Bench::real_time(true);
    block_on(async {
        let recorder = bench.connected().await;
        let recording = first(&recorder).await;
        let finished = or(
            async {
                let download = recorder.download(recording, bench.path());
                Some(download.await)
            },
            async {
                event(&recorder, is_progress).await;
                None
            },
        )
        .await;
        assert!(finished.is_none());
        recorder.status().await.unwrap();
        assert_eq!(bench.platform.leaves.load(Ordering::SeqCst), 1);
        assert!(!bench.sim().has_station());

        bench.copy(&recorder).await;
        let requests = bench.sent("TCP");
        assert_eq!(requests.len(), 2);
        assert_ne!(requests[1], "TCP GET r1 0");
    });
}

#[test]
fn a_panic_ends_only_its_connection() {
    let bench = Bench::real_time(false);
    block_on(async {
        let recorder = bench.connected().await;
        bench.platform.panics.store(true, Ordering::SeqCst);
        assert!(is_disconnected(&recorder.status().await));
        recorder.disconnect().await;
        assert!(!bench.sim().is_connected());
        bench.platform.panics.store(false, Ordering::SeqCst);
        bench.connected().await.status().await.unwrap();
    });
}

#[test]
fn debug_output_hides_the_wifi_password() {
    let access = HotspotAccess::new("TOY-AP", "hotspot-secret");
    assert!(!format!("{access:?}").contains("hotspot-secret"));
}

#[test]
fn a_delete_dropped_before_the_command_is_never_sent() {
    let bench = Bench::real_time(false);
    block_on(async {
        let recorder = bench.connected().await;
        let copy = bench.copy(&recorder).await;
        // The core is still comparing the listing.
        bench.platform.hold("LISTED", 0);
        bench.drop_while_holding(recorder.delete(copy)).await;
        bench.platform.release();
        assert_eq!(recorder.recordings().await.unwrap().len(), 3);
        assert!(bench.sent("DELETE").is_empty());
    });
}

#[test]
fn a_finished_copy_is_found_again_without_a_transfer() {
    let (bench, _) = Bench::simulated_time(true);
    block_on(async {
        let recorder = bench.connected().await;
        bench.copy(&recorder).await;
        // Nothing but the file survives a restart, so the second copy has only that.
        let copy = bench.copy(&recorder).await;
        assert_eq!(bench.sent("GET").len(), 1);
        assert_eq!(copy.path(), bench.file("toy").to_str().unwrap());

        fs::write(copy.path(), "damaged").unwrap();
        let copy = bench.copy(&recorder).await;
        assert_eq!(bench.sent("GET").len(), 2);
        recorder.delete(copy).await.unwrap();
    });
}

#[test]
fn a_damaged_partial_file_is_dropped() {
    // One damage is repeated by the recorder on resume, the other only fails the CRC-32.
    for damaged in [2499, 7] {
        let bench = Bench::real_time(false);
        block_on(async {
            let recorder = bench.connected().await;
            let recording = first(&recorder).await;
            bench.platform.hold("DATA", 20);
            let download = recorder.download(recording.clone(), bench.path());
            bench.drop_while_holding(download).await;
            bench.platform.release();
            recorder.status().await.unwrap();

            let partial = bench.file("partial");
            let mut data = fs::read(&partial).unwrap();
            data.truncate(2500);
            data[damaged] ^= 1;
            fs::write(&partial, data).unwrap();
            let result = recorder.download(recording, bench.path()).await;
            assert!(matches!(result, Err(RecorderError::InvalidData { .. })));

            bench.copy(&recorder).await;
            assert_eq!(bench.sent("GET").last().unwrap(), "GET r1 0");
        });
    }
}

#[test]
fn cancelling_before_the_access_point_is_joined_gets_the_link_back() {
    let bench = Bench::real_time(true);
    block_on(async {
        let recorder = bench.connected().await;
        let recording = first(&recorder).await;
        bench.platform.hold("ACCESS", 0);
        let download = recorder.download(recording, bench.path());
        bench.drop_while_holding(download).await;
        bench.platform.release();
        recorder.status().await.unwrap();
        bench.copy(&recorder).await;
    });
}

#[test]
fn one_client_connects_a_recorder_once() {
    let (bench, _) = Bench::simulated_time(true);
    block_on(async {
        let recorder = bench.connected().await;
        let second = bench.connect(IfUnregistered::Fail).await;
        assert_eq!(second.unwrap_err(), RecorderError::Busy);
        recorder.status().await.unwrap();
        recorder.disconnect().await;
        bench.connected().await;
    });
}

#[test]
fn a_platform_that_never_answers_cannot_hold_a_call() {
    let (bench, clock) = Bench::simulated_time(true);
    block_on(async {
        let recorder = bench.connected().await;
        bench.platform.hangs.store(true, Ordering::SeqCst);
        assert!(is_disconnected(&recorder.status().await));
        recorder.disconnect().await;
        // 10 seconds each for the write and the disconnect.
        assert_eq!(clock.now(), Duration::from_secs(20));
        let scan = bench.client.discover(Duration::from_secs(5)).await;
        assert!(matches!(scan, Err(RecorderError::Platform { .. })));
        assert_eq!(clock.now(), Duration::from_secs(35));
    });
}
