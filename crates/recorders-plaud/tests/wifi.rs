//! Downloads over the recorder's Wi-Fi, with a real TCP connection on this
//! computer.

#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

mod common;

use std::{
    io::Write,
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use common::{Bench, block_on, event};
use futures_lite::future::{or, zip};
use plaud_simulator::{CommandFault, FileFault, Options, WifiFault};
use recorders_core::{
    CancelToken, Clock, Download, DownloadOutcome, Event, ManualClock, Phase, Recorder,
    RecorderError, Recording, SystemClock,
};
use recorders_plaud::testing::silence;

const SECONDS: usize = 45 * 60;
/// The recording bytes in one Wi-Fi message.
const PART: usize = 8624;
/// The parts of the recording that is this long.
const PARTS: usize = 509;

fn options() -> Options {
    Options {
        recordings: vec![(1_789_910_000, Duration::from_secs(SECONDS as u64))],
        // Sooner than a real one, so that the tests need less time.
        wifi_start: Duration::from_millis(100),
        ..Options::default()
    }
}

/// A bench with one long recording, in real time.
async fn bench() -> Bench {
    Bench::with_wifi(options(), Arc::new(SystemClock::default())).await
}

/// Like [`bench`], for tests without a TCP connection.
async fn simulated_time() -> Bench {
    Bench::with_wifi(options(), Arc::new(ManualClock::default())).await
}

async fn listed(recorder: &Recorder) -> Recording {
    recorder.recordings().await.unwrap().remove(0)
}

fn fail(bench: &Bench, after: usize, fault: WifiFault) {
    bench
        .air
        .with(|recorder, _| recorder.fail_wifi_message(after, fault));
}

#[track_caller]
fn assert_playable(download: &Download) {
    // The Bluetooth tests expect the same of their copies.
    assert!(std::fs::read(download.copy().path()).unwrap() == silence(SECONDS * 50));
}

/// The range of each Wi-Fi transfer that the recorder was asked for.
fn ranges(bench: &Bench) -> Vec<(u32, u32)> {
    bench.air.with(|recorder, _| {
        let messages = recorder.received_over_wifi().iter();
        let fetches = messages.filter(|message| message.command == 12);
        fetches
            .map(|fetch| (fetch.number("start").unwrap(), fetch.number("end").unwrap()))
            .collect()
    })
}

fn is_wifi_on(bench: &Bench) -> bool {
    bench.air.with(|recorder, _| recorder.is_wifi_on())
}

fn leaves(bench: &Bench) -> u32 {
    bench.air.network(|network| network.leaves)
}

/// The access point is off, the phone is back on its network after one visit,
/// and the Bluetooth link was never interrupted.
#[track_caller]
fn assert_restored(bench: &Bench) {
    assert!(!is_wifi_on(bench));
    assert!(!bench.air.network(|network| network.is_joined));
    assert_eq!(leaves(bench), 1);
    assert_eq!(bench.air.connections(), 1);
}

/// Waits until this many parts are in the local file.
async fn progress(recorder: &Recorder, parts: usize) {
    event(recorder, |event| {
        matches!(event, Event::DownloadProgress { bytes, .. } if *bytes >= (parts * PART) as u64)
    })
    .await;
}

#[test]
fn a_large_recording_uses_wifi() {
    block_on(async {
        // The access point starts as slowly as a real one.
        let wifi_start = Options::default().wifi_start;
        let options = Options {
            wifi_start,
            ..options()
        };
        let bench = Bench::with_wifi(options, Arc::new(SystemClock::default())).await;
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        let bytes = recording.bytes as u32;
        assert_eq!(bytes.div_ceil(PART as u32), PARTS as u32);
        let download = recorder.download(recording, bench.path()).await.unwrap();
        assert_playable(&download);
        assert_eq!(download.network_not_restored(), None);
        assert_eq!(ranges(&bench), [(0, bytes)]);
        assert!(bench.starts().is_empty());
        assert_restored(&bench);
        recorder.status().await.unwrap();
    });
}

#[test]
fn a_small_recording_uses_wifi_too() {
    block_on(async {
        let options = Options {
            recordings: vec![(1_789_910_000, Duration::from_secs(1))],
            ..options()
        };
        let bench = Bench::with_wifi(options, Arc::new(SystemClock::default())).await;
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        let bytes = recording.bytes as u32;
        let download = recorder.download(recording, bench.path()).await.unwrap();
        assert!(std::fs::read(download.copy().path()).unwrap() == silence(50));
        assert_eq!(ranges(&bench), [(0, bytes)]);
        assert!(bench.starts().is_empty());
        assert_restored(&bench);
    });
}

/// A bench that lists recordings of these lengths in this order, in real time.
async fn bench_with(seconds: &[usize]) -> Bench {
    let recording = |(index, seconds): (usize, &usize)| {
        // The driver lists the newest one first.
        let id = 1_789_910_000 - 10_000 * index as u32;
        (id, Duration::from_secs(*seconds as u64))
    };
    let options = Options {
        recordings: seconds.iter().enumerate().map(recording).collect(),
        ..options()
    };
    Bench::with_wifi(options, Arc::new(SystemClock::default())).await
}

/// The copies last this long, in this order.
#[track_caller]
fn assert_all_playable(outcomes: &[Arc<DownloadOutcome>], seconds: &[usize]) {
    assert_eq!(outcomes.len(), seconds.len());
    for (outcome, seconds) in outcomes.iter().zip(seconds) {
        let copy = outcome.download().unwrap().copy();
        assert!(std::fs::read(copy.path()).unwrap() == silence(seconds * 50));
    }
}

#[test]
fn several_recordings_share_one_visit() {
    use recorders_core::{Hotspot, PlatformError, TransportSelector, WifiTransport};
    use std::sync::Mutex;

    struct Selector {
        asked: Mutex<Vec<(String, u64)>>,
        hotspot: Arc<dyn Hotspot>,
    }

    #[recorders_core::async_trait]
    impl TransportSelector for Selector {
        async fn select(
            &self,
            recording: Recording,
            remaining_bytes: u64,
            _: bool,
        ) -> Result<Option<Arc<WifiTransport>>, PlatformError> {
            let asked = (recording.id, remaining_bytes);
            self.asked.lock().unwrap().push(asked);
            Ok(Some(WifiTransport::new(self.hotspot.clone())))
        }
    }

    block_on(async {
        let mut bench = bench_with(&[1, 60, 2]).await;
        let selector = Arc::new(Selector {
            asked: Mutex::default(),
            hotspot: Arc::new(bench.air.clone()),
        });
        bench.client = bench.client.with_transport_selector(selector.clone());
        let recorder = bench.connected().await;
        let recordings = recorder.recordings().await.unwrap();
        let outcomes = recorder.download_all(recordings.clone(), bench.path());
        assert_all_playable(&outcomes.await.unwrap(), &[1, 60, 2]);

        let whole = |recording: &Recording| (0, recording.bytes as u32);
        let expected: Vec<_> = recordings.iter().map(whole).collect();
        assert_eq!(ranges(&bench), expected);
        assert!(bench.starts().is_empty());
        assert_eq!(bench.count(10), 1, "one access point");
        assert_restored(&bench);
        let total = recordings.iter().map(|recording| recording.bytes).sum();
        let asked = selector.asked.lock().unwrap().clone();
        assert_eq!(asked, [(recordings[0].id.clone(), total)]);
        recorder.status().await.unwrap();
    });
}

#[test]
fn bluetooth_continues_with_all_recordings_that_wifi_left() {
    block_on(async {
        let bench = bench_with(&[1, SECONDS, 2]).await;
        let recorder = bench.connected().await;
        let recordings = recorder.recordings().await.unwrap();
        let kept = PARTS - 20;
        // The first recording is a single part.
        fail(&bench, 1 + kept, WifiFault::Disconnect);
        let outcomes = recorder.download_all(recordings.clone(), bench.path());
        assert_all_playable(&outcomes.await.unwrap(), &[1, SECONDS, 2]);
        assert_eq!(ranges(&bench).len(), 2);
        assert_eq!(bench.starts(), [(kept * PART) as u32, 0]);
        assert_restored(&bench);
    });
}

#[test]
fn several_cancelled_downloads_continue_where_they_stopped() {
    block_on(async {
        let bench = bench_with(&[1, SECONDS, 2]).await;
        let recorder = bench.connected().await;
        let recordings = recorder.recordings().await.unwrap();
        fail(&bench, 1 + 50, WifiFault::Stall);
        let token = CancelToken::new();
        let cancellable = recorder.with_cancel(token.clone());
        let cancel = async {
            progress(&recorder, 50).await;
            token.cancel();
            std::future::pending().await
        };
        let downloads = cancellable.download_all(recordings.clone(), bench.path());
        let error = or(downloads, cancel).await.unwrap_err();
        assert_eq!(error, RecorderError::Cancelled);
        assert_restored(&bench);

        let outcomes = recorder.download_all(recordings.clone(), bench.path());
        assert_all_playable(&outcomes.await.unwrap(), &[1, SECONDS, 2]);
        let [first, second, third] = [0, 1, 2].map(|index| recordings[index].bytes as u32);
        let offset = (50 * PART) as u32;
        let expected = [(0, first), (0, second), (offset, second), (0, third)];
        assert_eq!(ranges(&bench), expected);
        assert!(bench.starts().is_empty());
    });
}

#[test]
fn bluetooth_is_used_without_a_way_to_join() {
    block_on(async {
        let without = Bench::new(options()).await;
        let occupied = simulated_time().await;
        let port = occupied.air.network(|network| network.port);
        let _other_program = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).unwrap();
        for (bench, case) in [(without, "no hotspot"), (occupied, "the port is in use")] {
            let recorder = bench.connected().await;
            let recording = listed(&recorder).await;
            recorder.download(recording, bench.path()).await.unwrap();
            assert_eq!(bench.starts(), [0], "{case}");
            assert_eq!(bench.count(10), 0, "{case}");
            assert_eq!(leaves(&bench), 0, "{case}");
        }
    });
}

/// Downloads with a fault, and expects that Bluetooth copies the rest.
async fn continues_over_bluetooth(fault: WifiFault) {
    let bench = bench().await;
    let recorder = bench.connected().await;
    let recording = listed(&recorder).await;
    let kept = PARTS - 20;
    fail(&bench, kept, fault);
    let download = recorder.download(recording, bench.path()).await;
    assert_playable(&download.unwrap());
    assert_eq!(bench.starts(), [(kept * PART) as u32], "{fault:?}");
    assert_eq!(ranges(&bench).len(), 1, "{fault:?}");
    assert_restored(&bench);
}

#[test]
fn a_broken_transfer_continues_over_bluetooth_from_the_last_byte() {
    block_on(async {
        for fault in [WifiFault::Disconnect, WifiFault::Damage, WifiFault::Lose] {
            continues_over_bluetooth(fault).await;
        }
    });
}

#[test]
fn bluetooth_continues_when_the_access_point_turns_off() {
    block_on(async {
        let bench = bench().await;
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        let kept = PARTS - 20;
        // Closing the access point can discard data still in the TCP buffers.
        // Stop sending and wait for the last part to reach the file first.
        fail(&bench, kept, WifiFault::Stall);
        let turn_off = async {
            progress(&recorder, kept).await;
            assert!(bench.air.with(|device, now| device.turn_wifi_off(now)));
        };
        let download = recorder.download(recording, bench.path());
        let (download, ()) = zip(download, turn_off).await;
        assert_playable(&download.unwrap());
        assert_eq!(bench.starts(), [(kept * PART) as u32]);
        assert_eq!(ranges(&bench).len(), 1);
        assert_restored(&bench);
    });
}

/// The recorder still reports its battery, which must not count as progress.
#[test]
fn a_silent_transfer_is_given_up() {
    block_on(async {
        let start = Instant::now();
        continues_over_bluetooth(WifiFault::Stall).await;
        assert!(start.elapsed() < Duration::from_secs(25));
    });
}

/// Large recordings take longer than the longest silence.
#[test]
fn a_transfer_can_take_long() {
    block_on(async {
        let bench = bench().await;
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        for part in [100, 200] {
            fail(&bench, part, WifiFault::Delay(Duration::from_secs(6)));
        }
        let download = recorder.download(recording, bench.path()).await.unwrap();
        assert_playable(&download);
        assert!(bench.starts().is_empty());
    });
}

#[test]
fn a_partial_file_from_bluetooth_continues_over_wifi() {
    block_on(async {
        let mut bench = bench().await;
        bench.use_wifi(false);
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        bench
            .air
            .with(|recorder, _| recorder.fail_file_packet(100, FileFault::Abort));
        let error = recorder.download(recording.clone(), bench.path()).await;
        assert!(matches!(error, Err(RecorderError::Refused { .. })));
        recorder.disconnect().await;

        bench.use_wifi(true);
        let recorder = bench.connected().await;
        let bytes = recording.bytes as u32;
        let download = recorder.download(recording, bench.path()).await.unwrap();
        assert_playable(&download);
        assert_eq!(ranges(&bench), [(100 * 208, bytes)]);
        assert_eq!(bench.starts(), [0]);
    });
}

#[test]
fn a_cancelled_transfer_leaves_everything_usable_and_continues() {
    block_on(async {
        for kept in [50, PARTS - 20] {
            let bench = bench().await;
            let recorder = bench.connected().await;
            let recording = listed(&recorder).await;
            fail(&bench, kept, WifiFault::Stall);
            let token = CancelToken::new();
            let cancellable = recorder.with_cancel(token.clone());
            let cancel = async {
                progress(&recorder, kept).await;
                token.cancel();
                std::future::pending().await
            };
            let start = Instant::now();
            let download = cancellable.download(recording.clone(), bench.path());
            let error = or(download, cancel).await.unwrap_err();
            assert_eq!(error, RecorderError::Cancelled);
            assert!(start.elapsed() < Duration::from_secs(8), "it stops at once");
            assert_restored(&bench);
            recorder.status().await.unwrap();

            // The access point is still closing now.
            let bytes = recording.bytes as u32;
            let download = recorder.download(recording, bench.path()).await.unwrap();
            assert_playable(&download);
            let offset = (kept * PART) as u32;
            assert_eq!(ranges(&bench), [(0, bytes), (offset, bytes)]);
            assert!(bench.starts().is_empty());
        }
    });
}

#[test]
fn without_the_network_bluetooth_copies_everything() {
    type Prepare = fn(&Bench);
    // What fails, how often the phone leaves, and after how many seconds
    // Bluetooth takes over at the latest.
    let cases: [(&str, Prepare, u32, u64); 4] = [
        (
            "the person declined",
            |bench| {
                bench
                    .air
                    .network(|network| network.join_error = Some("declined".into()));
            },
            1,
            5,
        ),
        (
            "nobody answers the question",
            |bench| bench.air.network(|network| network.join_hangs = true),
            1,
            90,
        ),
        (
            "the access point is refused",
            |bench| {
                // Also when the driver asks again.
                bench.air.with(|recorder, _| {
                    recorder.fail_command(10, CommandFault::Status(4));
                    recorder.fail_command(10, CommandFault::Status(4));
                });
            },
            0,
            10,
        ),
        (
            "the access point is ignored",
            |bench| {
                bench
                    .air
                    .with(|recorder, _| recorder.fail_command(10, CommandFault::Ignore));
            },
            0,
            10,
        ),
    ];
    block_on(async {
        for (case, prepare, expected, limit) in cases {
            let bench = simulated_time().await;
            let recorder = bench.connected().await;
            let recording = listed(&recorder).await;
            prepare(&bench);
            let start = bench.clock.now();
            let download = recorder.download(recording, bench.path()).await.unwrap();
            let elapsed = bench.clock.now() - start;
            assert_playable(&download);
            assert_eq!(download.network_not_restored(), None, "{case}");
            assert!(elapsed < Duration::from_secs(limit), "{case}: {elapsed:?}");
            assert_eq!(bench.starts(), [0], "{case}");
            assert_eq!(leaves(&bench), expected, "{case}");
            assert!(!is_wifi_on(&bench), "{case}");
            recorder.status().await.unwrap();
        }
    });
}

/// A bench whose phone refuses to join, and whose Bluetooth link can then stay
/// slow. In real time, because a simulated clock skips the search for the
/// recorder, and with it the whole limit of a new link.
async fn declined(slows_link: bool) -> Bench {
    let options = Options {
        slows_link,
        ..options()
    };
    let bench = Bench::with_wifi(options, Arc::new(SystemClock::default())).await;
    bench
        .air
        .network(|network| network.join_error = Some("declined".into()));
    bench
}

#[test]
fn a_link_that_wifi_left_slow_is_replaced_before_a_long_transfer() {
    block_on(async {
        for (slows_link, connections) in [(true, 2), (false, 1)] {
            let bench = declined(slows_link).await;
            let recorder = bench.connected().await;
            let recording = listed(&recorder).await;
            let download = recorder.download(recording, bench.path()).await.unwrap();
            assert_playable(&download);
            assert_eq!(bench.air.connections(), connections);
            recorder.status().await.unwrap();
        }
    });
}

async fn until(condition: impl Fn() -> bool) {
    while !condition() {
        async_io::Timer::after(Duration::from_millis(1)).await;
    }
}

/// Waits until a reply is on its way over the link that Wi-Fi left slow.
async fn slow_reply(bench: &Bench) {
    until(|| {
        let commands = bench.commands();
        let closing = commands.iter().position(|command| *command == 13);
        closing.is_some_and(|closing| commands[closing..].contains(&3))
    })
    .await;
}

fn press_button(bench: &Bench) {
    bench.air.with(|recorder, now| recorder.press_button(now));
}

async fn reported_recording(recorder: &Recorder) {
    event(recorder, |event| {
        matches!(
            event,
            Event::PhaseChanged {
                phase: Phase::Recording { .. }
            }
        )
    })
    .await;
}

#[test]
fn cancelling_while_the_link_is_replaced_keeps_the_connection() {
    block_on(async {
        let bench = declined(true).await;
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        // The driver pauses between its attempts, which leaves time to cancel.
        bench.air.refuse_connections(2);
        let token = CancelToken::new();
        let cancel = async {
            until(|| bench.air.connections() > 1).await;
            token.cancel();
        };
        let cancellable = recorder.with_cancel(token.clone());
        let download = cancellable.download(recording, bench.path());
        let (error, ()) = zip(download, cancel).await;
        assert!(matches!(error, Err(RecorderError::Cancelled)), "{error:?}");
        recorder.status().await.unwrap();
        assert!(bench.starts().is_empty());
    });
}

#[test]
fn a_link_that_cannot_be_replaced_ends_the_connection() {
    block_on(async {
        let bench = declined(true).await;
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        bench.air.refuse_connections(100);
        let error = recorder.download(recording, bench.path()).await;
        assert!(
            matches!(error, Err(RecorderError::Disconnected { .. })),
            "{error:?}"
        );
    });
}

#[test]
fn a_recording_that_starts_between_two_links_is_reported() {
    block_on(async {
        let bench = declined(true).await;
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        bench.air.refuse_connections(2);
        let press = async {
            until(|| bench.air.connections() > 1).await;
            press_button(&bench);
        };
        let (error, ()) = zip(recorder.download(recording, bench.path()), press).await;
        assert!(matches!(error, Err(RecorderError::Busy)), "{error:?}");
        assert!(bench.starts().is_empty());
        reported_recording(&recorder).await;
        recorder.stop().await.unwrap();
    });
}

#[test]
fn a_recording_that_starts_on_a_slow_link_stops_the_download() {
    block_on(async {
        let bench = declined(true).await;
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        let press = async {
            slow_reply(&bench).await;
            press_button(&bench);
        };
        let (error, ()) = zip(recorder.download(recording, bench.path()), press).await;
        assert!(matches!(error, Err(RecorderError::Busy)), "{error:?}");
        assert!(bench.starts().is_empty());
        assert_eq!(bench.air.connections(), 1);
        reported_recording(&recorder).await;
    });
}

#[test]
fn a_late_reply_on_a_slow_link_does_not_answer_the_next_command() {
    block_on(async {
        let bench = declined(true).await;
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        let token = CancelToken::new();
        let cancel = async {
            slow_reply(&bench).await;
            token.cancel();
        };
        let cancellable = recorder.with_cancel(token.clone());
        let download = cancellable.download(recording, bench.path());
        let (error, ()) = zip(download, cancel).await;
        assert!(matches!(error, Err(RecorderError::Cancelled)), "{error:?}");
        press_button(&bench);
        recorder.stop().await.unwrap();
    });
}

#[test]
fn a_lost_reply_does_not_hide_that_the_access_point_is_off() {
    block_on(async {
        let clock = Arc::new(ManualClock::default());
        let bench = Bench::with_wifi(options(), clock.clone()).await;
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        bench
            .air
            .network(|network| network.join_error = Some("declined".into()));
        bench
            .air
            .with(|recorder, _| recorder.fail_command(13, CommandFault::LoseReply));
        let start = clock.now();
        let download = recorder.download(recording, bench.path()).await.unwrap();
        assert_playable(&download);
        let elapsed = clock.now() - start;
        assert!(elapsed < Duration::from_secs(4), "{elapsed:?}");
    });
}

#[test]
fn a_recording_that_starts_does_not_stop_the_transfer() {
    block_on(async {
        let bench = bench().await;
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        fail(&bench, 100, WifiFault::PressButton);
        let download = recorder.download(recording, bench.path()).await.unwrap();
        assert_playable(&download);
        assert!(bench.starts().is_empty());
        assert_restored(&bench);
        event(&recorder, |event| {
            matches!(
                event,
                Event::PhaseChanged {
                    phase: Phase::Recording { .. }
                }
            )
        })
        .await;
        let phase = recorder.status().await.unwrap().phase;
        assert!(matches!(phase, Phase::Recording { .. }));
    });
}

/// Bluetooth carries no file while the recorder records.
#[test]
fn a_transfer_that_breaks_during_a_recording_waits_for_its_end() {
    block_on(async {
        let bench = bench().await;
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        let kept = PARTS - 20;
        fail(&bench, 100, WifiFault::PressButton);
        fail(&bench, kept, WifiFault::Disconnect);
        let busy = recorder.download(recording.clone(), bench.path()).await;
        assert_eq!(busy.unwrap_err(), RecorderError::Busy);
        assert_restored(&bench);
        assert!(bench.air.with(|recorder, _| recorder.active().is_some()));

        recorder.stop().await.unwrap();
        let bytes = recording.bytes as u32;
        let download = recorder.download(recording, bench.path()).await.unwrap();
        assert_playable(&download);
        assert_eq!(ranges(&bench), [(0, bytes), ((kept * PART) as u32, bytes)]);
        assert!(bench.starts().is_empty());
    });
}

#[test]
fn a_transfer_completes_without_the_bluetooth_link() {
    block_on(async {
        let bench = bench().await;
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        fail(&bench, 100, WifiFault::DropLink);
        let download = recorder.download(recording, bench.path()).await.unwrap();
        assert_playable(&download);
        assert!(bench.starts().is_empty());
        assert_eq!(leaves(&bench), 1);
        let status = recorder.status().await;
        assert!(matches!(status, Err(RecorderError::Disconnected { .. })));
        bench.connected().await.status().await.unwrap();
    });
}

#[test]
fn an_access_point_that_was_left_on_is_replaced() {
    block_on(async {
        let bench = bench().await;
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        fail(&bench, 100, WifiFault::DropLink);
        fail(&bench, 120, WifiFault::Disconnect);
        let error = recorder.download(recording.clone(), bench.path()).await;
        assert!(matches!(error, Err(RecorderError::Disconnected { .. })));
        assert_eq!(leaves(&bench), 1);
        // Nobody could turn it off. The password of the next transfer differs.
        assert!(is_wifi_on(&bench));

        let recorder = bench.connected().await;
        let bytes = recording.bytes as u32;
        let download = recorder.download(recording, bench.path()).await.unwrap();
        assert_playable(&download);
        assert_eq!(ranges(&bench), [(0, bytes), (120 * PART as u32, bytes)]);
        assert!(bench.starts().is_empty());
        assert!(!is_wifi_on(&bench));
        assert_eq!(leaves(&bench), 2);
    });
}

#[test]
fn disconnecting_ends_a_transfer() {
    block_on(async {
        let bench = bench().await;
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        fail(&bench, 50, WifiFault::Stall);
        let disconnect = async {
            progress(&recorder, 50).await;
            let start = Instant::now();
            recorder.disconnect().await;
            start.elapsed()
        };
        let download = recorder.download(recording, bench.path());
        let (error, elapsed) = zip(download, disconnect).await;
        assert!(matches!(error, Err(RecorderError::Disconnected { .. })));
        assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
        assert_restored(&bench);
    });
}

#[test]
fn lost_replies_do_not_leave_the_access_point_on() {
    block_on(async {
        // The recorder repeats its reply to command 10 when the network is up.
        for (command, fault, sent) in [
            (10, CommandFault::LoseReply, 1),
            (13, CommandFault::LoseReply, 2),
            (13, CommandFault::Ignore, 2),
        ] {
            let bench = bench().await;
            let recorder = bench.connected().await;
            let recording = listed(&recorder).await;
            bench
                .air
                .with(|recorder, _| recorder.fail_command(command, fault));
            let download = recorder.download(recording, bench.path()).await.unwrap();
            assert_playable(&download);
            assert_eq!(bench.count(command), sent, "{command} {fault:?}");
            assert!(bench.starts().is_empty(), "{command} {fault:?}");
            assert_restored(&bench);
            recorder.status().await.unwrap();
        }
    });
}

#[test]
fn a_network_that_cannot_be_restored_is_reported_with_the_copy() {
    block_on(async {
        let bench = bench().await;
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        bench
            .air
            .network(|network| network.leave_error = Some("the old network is gone".into()));
        let download = recorder.download(recording, bench.path()).await.unwrap();
        assert_playable(&download);
        let reason = download.network_not_restored().unwrap();
        assert!(reason.contains("the old network is gone"), "{reason}");
        assert!(!is_wifi_on(&bench));
        event(&recorder, |event| {
            matches!(event, Event::NetworkNotRestored { .. })
        })
        .await;
    });
}

#[test]
fn a_stranger_who_connects_first_does_no_harm() {
    // It asks for a WebSocket as the recorder does, and sends four bytes.
    let websocket = [
        b"GET // HTTP/1.1\r\nHost: phone\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
          Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
            .as_slice(),
        &[0x82, 0x84, 0, 0, 0, 0, 1, 2, 3, 4],
    ]
    .concat();
    let strangers = [
        ("silent", Vec::new()),
        ("not HTTP", b"hello\r\n\r\n".to_vec()),
        ("without the key", websocket),
    ];
    block_on(async {
        for (case, sent) in strangers {
            let bench = bench().await;
            let recorder = bench.connected().await;
            let recording = listed(&recorder).await;
            bench.air.network(|network| network.is_dialed = false);
            let air = bench.air.clone();
            let stranger = thread::spawn(move || {
                let port = air.network(|network| network.port);
                // Not earlier: the driver tries the port before it joins.
                while !air.network(|network| network.is_joined) {
                    thread::sleep(Duration::from_millis(1));
                }
                let mut stream = loop {
                    if let Ok(stream) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)) {
                        break stream;
                    }
                    thread::sleep(Duration::from_millis(1));
                };
                stream.write_all(&sent).unwrap();
                air.network(|network| network.is_dialed = true);
                stream
            });
            let download = recorder.download(recording, bench.path()).await.unwrap();
            let _stream = stranger.join().unwrap();
            assert_playable(&download);
            assert!(bench.starts().is_empty(), "{case}");
            assert_restored(&bench);
        }
    });
}

#[test]
fn nothing_that_an_application_sees_contains_the_password() {
    type Prepare = fn(&Bench);
    let cases: [(&str, Prepare); 4] = [
        ("success", |_| {}),
        ("no way back", |bench| {
            bench
                .air
                .network(|network| network.leave_error = Some("no".into()));
        }),
        ("a broken transfer", |bench| {
            fail(bench, 10, WifiFault::DropLink);
            fail(bench, 20, WifiFault::Damage);
        }),
        ("a recording", |bench| {
            fail(bench, 10, WifiFault::PressButton);
            fail(bench, 20, WifiFault::Disconnect);
        }),
    ];
    block_on(async {
        let mut passwords = Vec::new();
        for (case, prepare) in cases {
            let bench = bench().await;
            let recorder = bench.connected().await;
            let recording = listed(&recorder).await;
            prepare(&bench);
            let mut seen = match recorder.download(recording, bench.path()).await {
                Ok(download) => format!("{download:?} {:?}", download.network_not_restored()),
                Err(error) => format!("{error:?} {error}"),
            };
            recorder.disconnect().await;
            while let Ok(event) = recorder.next_event().await {
                seen += &format!("{event:?}");
            }
            seen += &format!("{recorder:?}");
            assert!(seen.contains("DownloadProgress"), "{case}");
            let password = bench.air.with(|recorder, _| {
                let mut received = recorder.received().iter();
                let opening = received.find(|received| received.command == 10).unwrap();
                String::from_utf8(opening.payload[1..].to_vec()).unwrap()
            });
            assert!(!seen.contains(&password), "{case}");
            assert!(!passwords.contains(&password), "each transfer has its own");
            passwords.push(password);
        }
    });
}

#[test]
fn cancelled_and_failed_selection_leave_the_recorder_ready_for_retry() {
    use recorders_core::{Hotspot, PlatformError, TransportSelector, WifiTransport};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Selector {
        attempts: AtomicUsize,
        cancel: Arc<CancelToken>,
        hotspot: Arc<dyn Hotspot>,
    }

    #[recorders_core::async_trait]
    impl TransportSelector for Selector {
        async fn select(
            &self,
            _: Recording,
            _: u64,
            _: bool,
        ) -> Result<Option<Arc<WifiTransport>>, PlatformError> {
            match self.attempts.fetch_add(1, Ordering::Relaxed) {
                0 => {
                    self.cancel.cancel();
                    std::future::pending().await
                }
                1 => Err(PlatformError::PermissionDenied {
                    reason: "Wi-Fi access denied".into(),
                }),
                2 => Err(PlatformError::Disconnected),
                _ => Ok(Some(WifiTransport::new(self.hotspot.clone()))),
            }
        }
    }

    block_on(async {
        let mut bench = bench().await;
        let token = CancelToken::new();
        bench.client = bench.client.with_transport_selector(Arc::new(Selector {
            attempts: AtomicUsize::new(0),
            cancel: token.clone(),
            hotspot: Arc::new(bench.air.clone()),
        }));
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        let cancelled = recorder
            .with_cancel(token)
            .download(recording.clone(), bench.path())
            .await;
        assert!(matches!(cancelled, Err(RecorderError::Cancelled)));
        let failed = recorder.download(recording.clone(), bench.path()).await;
        assert!(matches!(
            failed,
            Err(RecorderError::PermissionDenied { .. })
        ));
        let offline = recorder.download(recording.clone(), bench.path()).await;
        assert!(
            matches!(offline, Err(RecorderError::Platform { .. })),
            "{offline:?}"
        );
        assert!(bench.starts().is_empty());
        assert_eq!(leaves(&bench), 0);
        let download = recorder.download(recording, bench.path()).await.unwrap();
        assert_playable(&download);
        assert!(!ranges(&bench).is_empty());
        assert_restored(&bench);
    });
}

#[test]
fn an_unresponsive_selector_does_not_end_the_connection() {
    use recorders_core::{PlatformError, TransportSelector, WifiTransport};

    struct Pending;

    #[recorders_core::async_trait]
    impl TransportSelector for Pending {
        async fn select(
            &self,
            _: Recording,
            _: u64,
            _: bool,
        ) -> Result<Option<Arc<WifiTransport>>, PlatformError> {
            std::future::pending().await
        }
    }

    block_on(async {
        let mut bench = simulated_time().await;
        bench.client = bench.client.with_transport_selector(Arc::new(Pending));
        let recorder = bench.connected().await;
        let recording = listed(&recorder).await;
        let result = recorder.download(recording.clone(), bench.path()).await;
        assert!(matches!(result, Err(RecorderError::Platform { .. })));
        assert_eq!(listed(&recorder).await, recording);
        assert!(bench.starts().is_empty());
        assert_eq!(leaves(&bench), 0);
    });
}
