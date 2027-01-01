//! Downloads over the access point, with a real TCP socket on this computer.

#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

mod common;

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use common::{Bench, event, opus_packets_of};
use futures_lite::future::{block_on, or, zip};
use genspark_simulator::{Action, Options, Stored, tone};
use recorders_core::{CancelToken, Event, ManualClock, Recorder, RecorderError, Recording};

/// 760,000 bytes, or 93 packets over Wi-Fi.
const PACKETS: usize = 19_000;

fn options() -> Options {
    with(PACKETS)
}

fn with(packets: usize) -> Options {
    Options {
        recordings: vec![Stored::tone("one.raw", packets)],
        ..Options::default()
    }
}

async fn listed(recorder: &Recorder) -> Recording {
    recorder.recordings().await.unwrap().remove(0)
}

/// Waits until this many bytes are in the local file.
async fn progress(recorder: &Recorder, wanted: u64) {
    event(
        recorder,
        |event| matches!(event, Event::DownloadProgress { bytes, .. } if *bytes >= wanted),
    )
    .await;
}

/// The recorder and the network are as before, and both still work.
async fn assert_usable(bench: &Bench, recorder: &Recorder) {
    recorder.status().await.unwrap();
    assert!(!bench.note.note(|note| note.is_wifi_on()));
    assert!(!bench.note.network(|network| network.is_joined));
}

#[test]
fn a_large_recording_uses_wifi_and_the_link_comes_back() {
    let bench = Bench::with_wifi(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let recording = listed(&recorder).await;
        let download = bench.download(&recorder, &recording).await.unwrap();
        assert_eq!(opus_packets_of(&download), tone(PACKETS));
        assert_eq!(download.network_not_restored(), None);
        assert_eq!(bench.requests("filect"), [(0, 1)]);
        assert!(bench.requests("opusfile").is_empty());
        assert_eq!(bench.note.commands("wifi"), ["wifi#1", "wifi#0"]);
        assert_eq!(bench.note.leaves(), 1);
        assert_usable(&bench, &recorder).await;
    });
}

#[test]
fn a_small_rest_uses_bluetooth() {
    let bench = Bench::with_wifi(with(18_749));
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let recording = listed(&recorder).await;
        assert_eq!(recording.bytes, 749_960);
        bench.download(&recorder, &recording).await.unwrap();
        assert!(bench.note.commands("wifi").is_empty());
    });
}

#[test]
fn a_lost_connection_continues_over_bluetooth_with_the_new_number() {
    let bench = Bench::with_wifi(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let recording = listed(&recorder).await;
        bench.fault(|faults| {
            faults.disconnect_wifi_after = Some(10);
            faults.renumbers_after_wifi = true;
        });
        let (sender, joined) = std::sync::mpsc::channel();
        let note = bench.note.clone();
        bench.note.when("opusfile", move |_| {
            sender
                .send(note.network(|network| network.is_joined))
                .unwrap();
        });
        let download = bench.download(&recorder, &recording).await.unwrap();
        assert_eq!(opus_packets_of(&download), tone(PACKETS));
        // The network does not wait for the slow rest.
        assert!(!joined.recv().unwrap());
        // Ten packets of 8,192 bytes arrived. Bluetooth has packets of 1,024.
        assert_eq!(bench.requests("opusfile")[..3], [(0, 1), (0, 81), (0, 82)]);
        // The first, 81 to 743, and the end.
        assert_eq!(bench.note.commands("opusfile#0#10#").len(), 665);
        assert_usable(&bench, &recorder).await;
    });
}

#[test]
fn a_recording_that_changed_meanwhile_is_not_continued() {
    let bench = Bench::with_wifi(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let recording = listed(&recorder).await;
        bench.fault(|faults| faults.disconnect_wifi_after = Some(10));
        bench
            .note
            .when("wifi#1", |note| note.files_mut()[0].end += 1);
        let result = bench.download(&recorder, &recording).await;
        assert_eq!(result.unwrap_err(), RecorderError::RecordingChanged);
        assert!(bench.requests("opusfile").is_empty());
        assert_usable(&bench, &recorder).await;
    });
}

#[test]
fn damaged_and_ignored_requests_are_repeated() {
    let bench = Bench::with_wifi(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let recording = listed(&recorder).await;
        bench.fault(|faults| {
            faults.ignored_wifi_requests = 1;
            faults.damaged_wifi_packets = 1;
        });
        let download = bench.download(&recorder, &recording).await.unwrap();
        assert_eq!(opus_packets_of(&download), tone(PACKETS));
        assert_eq!(bench.requests("filect"), [(0, 1), (0, 1), (1, 1)]);
        assert!(bench.requests("opusfile").is_empty());
    });
}

#[test]
fn a_silent_access_point_is_given_up_after_five_seconds() {
    let bench = Bench::with_wifi(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let recording = listed(&recorder).await;
        bench.fault(|faults| faults.stall_wifi_after = Some(5));
        let start = Instant::now();
        let download = bench.download(&recorder, &recording).await.unwrap();
        assert!(start.elapsed() >= Duration::from_secs(5));
        assert_eq!(opus_packets_of(&download), tone(PACKETS));
        assert_eq!(bench.note.commands("filecmd"), ["filecmd#0"]);
        assert_eq!(bench.requests("opusfile")[..2], [(0, 1), (0, 41)]);
    });
}

/// Cancels while 40 packets are in the local file, then downloads again.
fn cancel_and_continue(packets: usize, lists_crc: bool) -> Vec<(u32, u32)> {
    let bench = Bench::with_wifi(Options {
        lists_crc,
        ..with(packets)
    });
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let recording = listed(&recorder).await;
        bench.fault(|faults| faults.stall_wifi_after = Some(40));
        let token = CancelToken::new();
        let cancellable = recorder.with_cancel(token.clone());
        let cancelling = async {
            progress(&recorder, 40 * 8192).await;
            token.cancel();
            std::future::pending().await
        };
        let result = or(bench.download(&cancellable, &recording), cancelling).await;
        assert_eq!(result.unwrap_err(), RecorderError::Cancelled);
        assert_eq!(bench.files("partial"), 1);
        assert_eq!(bench.note.commands("filecmd"), ["filecmd#0"]);
        assert_eq!(bench.note.commands("wifi"), ["wifi#1", "wifi#0"]);
        assert_usable(&bench, &recorder).await;

        bench.fault(|faults| faults.stall_wifi_after = None);
        bench.note.note(|note| note.clear_log());
        let download = bench.download(&recorder, &recording).await.unwrap();
        assert_eq!(opus_packets_of(&download), tone(packets));
        bench.requests("filect")
    })
}

#[test]
fn a_cancelled_transfer_leaves_a_usable_recorder_and_continues() {
    assert_eq!(cancel_and_continue(30_000, true), [(0, 1), (0, 41)]);
    // The rest is small now.
    assert_eq!(cancel_and_continue(PACKETS, true), []);
}

#[test]
fn without_a_checksum_a_continued_transfer_compares_everything() {
    assert_eq!(cancel_and_continue(PACKETS, false), [(0, 1)]);
}

#[test]
fn a_complete_copy_is_good_although_the_link_stays_down() {
    let bench = Bench::with_wifi(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let recording = listed(&recorder).await;
        bench.note.network(|network| network.failed_connects = 100);
        let download = bench.download(&recorder, &recording).await.unwrap();
        assert_eq!(opus_packets_of(&download), tone(PACKETS));
        assert!(matches!(
            recorder.status().await,
            Err(RecorderError::Disconnected { .. })
        ));
    });
}

#[test]
fn a_network_that_cannot_be_restored_is_reported_with_the_copy() {
    let bench = Bench::with_wifi(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let recording = listed(&recorder).await;
        bench
            .note
            .network(|network| network.leave_error = Some("the old network is gone".into()));
        let download = bench.download(&recorder, &recording).await.unwrap();
        assert_eq!(opus_packets_of(&download), tone(PACKETS));
        let reason = download.network_not_restored().unwrap();
        assert!(reason.contains("the old network is gone"), "{reason}");
        event(&recorder, |event| {
            matches!(event, Event::NetworkNotRestored { .. })
        })
        .await;
    });
}

#[test]
fn an_access_point_that_ignores_the_end_turns_itself_off() {
    let bench = Bench::with_wifi(Options {
        unused_wifi_limit: Duration::from_secs(3),
        ..options()
    });
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let recording = listed(&recorder).await;
        bench.fault(|faults| {
            faults.keeps_wifi_on = true;
            faults.disconnect_wifi_after = Some(10);
        });
        let download = bench.download(&recorder, &recording).await.unwrap();
        assert_eq!(opus_packets_of(&download), tone(PACKETS));
        assert_usable(&bench, &recorder).await;
    });
}

#[test]
fn the_button_ends_a_transfer_when_bluetooth_stays_up() {
    let bench = Bench::with_wifi(Options {
        wifi_drops_link: false,
        ..options()
    });
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let recording = listed(&recorder).await;
        bench.fault(|faults| faults.stall_wifi_after = Some(5));
        let pressing = async {
            progress(&recorder, 5 * 8192).await;
            bench.note.press(Action::Start);
            std::future::pending().await
        };
        let result = or(bench.download(&recorder, &recording), pressing).await;
        assert_eq!(result.unwrap_err(), RecorderError::Busy);
        assert!(bench.note.note(|note| note.active_file().is_some()));
        recorder.stop().await.unwrap();
        assert_usable(&bench, &recorder).await;
        assert_eq!(bench.note.connects(), 1);
    });
}

#[test]
fn disconnecting_does_not_wait_for_the_link() {
    let bench = Bench::with_wifi(options());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let recording = listed(&recorder).await;
        bench.fault(|faults| faults.stall_wifi_after = Some(5));
        let disconnecting = async {
            progress(&recorder, 5 * 8192).await;
            bench.note.network(|network| network.failed_connects = 100);
            let start = Instant::now();
            recorder.disconnect().await;
            start.elapsed()
        };
        let (result, elapsed) = zip(bench.download(&recorder, &recording), disconnecting).await;
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        assert!(matches!(result, Err(RecorderError::Disconnected { .. })));
        assert!(!bench.note.note(|note| note.is_wifi_on()));
        assert!(!bench.note.network(|network| network.is_joined));
    });
}

/// Returns when the download went on over Bluetooth, or ended, counted from the
/// request for the access point. No socket takes part, so time can be simulated.
fn resumed_after(refuse: impl FnOnce(&Bench)) -> u64 {
    let bench = Bench::build(options(), true, Arc::new(ManualClock::default()));
    let times = Arc::new(Mutex::new(Vec::new()));
    for command in ["wifi#1", "opusfile"] {
        let (times, clock) = (times.clone(), bench.clock.clone());
        bench
            .note
            .when(command, move |_| times.lock().unwrap().push(clock.now()));
    }
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let recording = listed(&recorder).await;
        refuse(&bench);
        match bench.download(&recorder, &recording).await {
            Ok(download) => assert_eq!(opus_packets_of(&download), tone(PACKETS)),
            Err(error) => {
                assert!(
                    matches!(error, RecorderError::Disconnected { .. }),
                    "{error:?}"
                );
                recorder.disconnect().await;
                times.lock().unwrap().push(bench.clock.now());
            }
        }
        assert_eq!(bench.note.leaves(), 1);
    });
    let times = times.lock().unwrap();
    (times[1] - times[0]).as_secs()
}

#[test]
fn a_refused_join_waits_until_the_access_point_turned_itself_off() {
    let seconds = resumed_after(|bench| {
        bench
            .note
            .network(|network| network.join_error = Some("the person declined".into()));
    });
    assert!((90..100).contains(&seconds), "{seconds}");
}

#[test]
fn an_unanswered_join_is_given_up() {
    let seconds = resumed_after(|bench| bench.note.network(|network| network.join_hangs = true));
    assert!((90..100).contains(&seconds), "{seconds}");
}

/// The connection ends, because the recorder needs one for the next command.
#[test]
fn a_recorder_that_is_gone_ends_the_wait() {
    let seconds = resumed_after(|bench| {
        bench.note.network(|network| {
            network.join_error = Some("the person declined".into());
            network.failed_connects = 1000;
        });
    });
    assert!((90..120).contains(&seconds), "{seconds}");
}

#[test]
fn a_selector_can_switch_radios_and_owns_the_selected_network() {
    use recorders_core::{
        Hotspot, HotspotAccess, PlatformError, TransportSelector, WifiTransport, async_trait,
    };

    struct SelectedHotspot {
        note: genspark_simulator::Simulator,
        calls: Arc<Mutex<Vec<&'static str>>>,
    }

    #[async_trait]
    impl Hotspot for SelectedHotspot {
        async fn join(&self, access: Arc<HotspotAccess>) -> Result<(), PlatformError> {
            self.calls.lock().unwrap().push("join");
            self.note.join(access).await
        }

        async fn leave(&self) -> Result<(), PlatformError> {
            self.calls.lock().unwrap().push("leave");
            self.note.leave().await
        }
    }

    struct Selector {
        hotspot: Arc<dyn Hotspot>,
        calls: Mutex<Vec<(Recording, u64, bool)>>,
    }

    #[async_trait]
    impl TransportSelector for Selector {
        async fn select(
            &self,
            recording: Recording,
            remaining_bytes: u64,
            wifi_available: bool,
        ) -> Result<Option<Arc<WifiTransport>>, PlatformError> {
            let mut calls = self.calls.lock().unwrap();
            calls.push((recording, remaining_bytes, wifi_available));
            Ok(if calls.len() == 2 {
                Some(WifiTransport::new(self.hotspot.clone()))
            } else {
                None
            })
        }
    }

    let mut bench = Bench::build(
        Options {
            recordings: vec![
                Stored::tone("one.raw", 100),
                Stored::tone("two.raw", 100),
                Stored::tone("three.raw", 100),
            ],
            ..Options::default()
        },
        false,
        Arc::new(recorders_core::SystemClock::default()),
    );
    let network_calls = Arc::new(Mutex::new(Vec::new()));
    let selector = Arc::new(Selector {
        hotspot: Arc::new(SelectedHotspot {
            note: bench.note.clone(),
            calls: network_calls.clone(),
        }),
        calls: Mutex::new(Vec::new()),
    });
    bench.client = bench.client.with_transport_selector(selector.clone());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let recordings = recorder.recordings().await.unwrap();
        assert_eq!(recordings.len(), 3);
        for (index, recording) in recordings.iter().enumerate() {
            bench.note.note(|note| note.clear_log());
            let download = bench.download(&recorder, recording).await.unwrap();
            assert_eq!(opus_packets_of(&download), tone(100));
            if index == 1 {
                assert!(!bench.requests("filect").is_empty());
                assert!(bench.requests("opusfile").is_empty());
            } else {
                assert!(!bench.requests("opusfile").is_empty());
                assert!(bench.requests("filect").is_empty());
            }
        }
        assert_eq!(*network_calls.lock().unwrap(), ["join", "leave"]);
        assert_usable(&bench, &recorder).await;

        bench.download(&recorder, &recordings[1]).await.unwrap();
        let calls = selector.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        for (call, recording) in calls.iter().zip(&recordings) {
            assert_eq!(&call.0, recording);
            assert_eq!(call.1, recording.bytes);
            assert!(call.2);
        }
        assert_eq!(*network_calls.lock().unwrap(), ["join", "leave"]);
    });
}

#[test]
fn a_selector_is_told_when_the_recorder_has_no_wifi() {
    use recorders_core::{Hotspot, PlatformError, TransportSelector, WifiTransport, async_trait};

    struct Selector(Mutex<Vec<bool>>, Arc<dyn Hotspot>);

    #[async_trait]
    impl TransportSelector for Selector {
        async fn select(
            &self,
            _recording: Recording,
            _remaining_bytes: u64,
            wifi_available: bool,
        ) -> Result<Option<Arc<WifiTransport>>, PlatformError> {
            self.0.lock().unwrap().push(wifi_available);
            Ok(Some(WifiTransport::new(self.1.clone())))
        }
    }

    let mut bench = Bench::with_wifi(Options {
        advertises_wifi: false,
        ..with(100)
    });
    let selector = Arc::new(Selector(
        Mutex::new(Vec::new()),
        Arc::new(bench.note.clone()),
    ));
    bench.client = bench.client.with_transport_selector(selector.clone());
    block_on(async {
        let (recorder, _) = bench.ready().await;
        let recording = listed(&recorder).await;
        let error = bench.download(&recorder, &recording).await.unwrap_err();
        assert!(matches!(error, RecorderError::Unsupported { .. }));
        assert_eq!(*selector.0.lock().unwrap(), [false]);
        assert!(bench.note.commands("wifi").is_empty());
        assert!(bench.requests("opusfile").is_empty());
    });
}
