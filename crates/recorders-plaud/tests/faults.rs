//! Rare failures: single lost packets, calls that are cancelled late, and
//! incomplete advertisements.

#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

mod common;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        mpsc,
    },
    time::Duration,
};

use common::{Bench, block_on};
use futures_lite::future::{or, yield_now};
use plaud_simulator::{Air, Cloud, CommandFault, NotePro, Options};
use recorders_core::{
    Advertisement, Bluetooth, CancelToken, Clock, GattProfile, IfUnregistered, ManualClock,
    Peripheral, PlatformError, RecorderClient, RecorderError, Result, WriteKind, async_trait,
};
use recorders_plaud::{
    plaud_driver, plaud_recorder,
    testing::{Http, Request, Response, sign_in_with},
};

type Platform<T> = std::result::Result<T, PlatformError>;

/// The simulated radio, with faults that the simulator cannot make.
#[derive(Clone)]
struct Radio {
    air: Air,
    /// Loses one notification of this length, once it is armed. 0 is off.
    lose: Arc<AtomicUsize>,
    /// Advertises without the byte that says whether there is an owner.
    hide_owner: bool,
}

#[async_trait]
impl Bluetooth for Radio {
    async fn scan(&self, s: Vec<String>, d: Duration) -> Platform<Vec<Advertisement>> {
        let mut found = self.air.scan(s, d).await?;
        if self.hide_owner {
            for advertisement in &mut found {
                advertisement.manufacturer_data[0].data[21..].fill(0);
            }
        }
        Ok(found)
    }

    fn peripheral(&self, _: String) -> Platform<Arc<dyn Peripheral>> {
        Ok(Arc::new(self.clone()))
    }
}

#[async_trait]
impl Peripheral for Radio {
    async fn connect(&self, profile: GattProfile) -> Platform<()> {
        self.air.connect(profile).await
    }
    async fn disconnect(&self) -> Platform<()> {
        self.air.disconnect().await
    }
    async fn max_write(&self, kind: WriteKind) -> Platform<u32> {
        self.air.max_write(kind).await
    }
    async fn write(&self, data: Vec<u8>, kind: WriteKind) -> Platform<()> {
        self.air.write(data, kind).await
    }
    async fn receive(&self) -> Platform<Vec<u8>> {
        loop {
            let value = self.air.receive().await?;
            let lost = self
                .lose
                .compare_exchange(value.len(), 0, SeqCst, SeqCst)
                .is_ok();
            if !lost {
                return Ok(value);
            }
        }
    }
    async fn read(&self, service: String, characteristic: String) -> Platform<Vec<u8>> {
        self.air.read(service, characteristic).await
    }
}

async fn radio(options: Options, hide_owner: bool) -> (Radio, Arc<RecorderClient>) {
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::default());
    let account = Cloud::new().sign_in().await.unwrap();
    let radio = Radio {
        air: Air::new(NotePro::new(options), clock.clone()),
        lose: Arc::default(),
        hide_owner,
    };
    let client = RecorderClient::with_clock(
        Arc::new(radio.clone()),
        None,
        vec![plaud_driver(account)],
        clock,
    );
    (radio, client)
}

/// Swift runs `cancellable { plaud.liveAudio() }`, and the task is cancelled
/// while the command runs. The command still succeeds, so the application has
/// live audio that it must be able to stop.
#[test]
fn live_audio_can_be_stopped_when_its_start_was_cancelled() {
    block_on(async {
        let bench = Bench::real_time().await;
        let (recorder, _) = bench.plaud().await;
        recorder.start().await.unwrap();
        bench.air.advance(Duration::from_secs(3));
        let token = CancelToken::new();
        let plaud = plaud_recorder(recorder.with_cancel(token.clone())).unwrap();
        let live = or(plaud.live_audio(), async {
            while bench.count(28) == 0 {
                yield_now().await;
            }
            token.cancel();
            std::future::pending().await
        })
        .await
        .expect("a command that started runs to its end");
        let stopped = live.stop().await;
        let stops_sent = bench.count(29);
        bench.air.advance(Duration::from_secs(5));
        for _ in 0..6 {
            live.next().await.unwrap();
        }
        assert_eq!(
            (stopped, stops_sent),
            (Ok(()), 1),
            "stop() did not stop it: pieces still arrive"
        );
    });
}

/// One lost packet in the first attempt, then one silence to command 1. The
/// protocol document says: "once after silence to command 1".
#[test]
fn one_silence_to_the_account_is_tried_again_also_after_a_lost_packet() {
    block_on(async {
        let (radio, client) = radio(Options::default(), false).await;
        // The request for the public key, the only notification of 3 bytes.
        radio.lose.store(3, SeqCst);
        radio
            .air
            .with(|recorder, _| recorder.fail_command(1, CommandFault::Ignore));
        let found = client.discover(Duration::from_secs(1)).await.unwrap();
        let connected = client.connect(found[0].clone(), IfUnregistered::Fail).await;
        assert!(
            connected.is_ok(),
            "{connected:?} after {} links",
            radio.air.connections()
        );
    });
}

/// Every byte arrived and the recorder said that the range is complete. Only the
/// notification that follows (command 29) is lost.
#[test]
fn a_lost_done_event_does_not_end_the_session() {
    block_on(async {
        let (radio, client) = radio(Options::default(), false).await;
        let found = client.discover(Duration::from_secs(1)).await.unwrap();
        let recorder = client
            .connect(found[0].clone(), IfUnregistered::Fail)
            .await
            .unwrap();
        let recording = recorder.recordings().await.unwrap().remove(0);
        let directory = tempfile::tempdir().unwrap();
        // Number, frame, and tag of event 29: 4 + 9 + 16 bytes.
        radio.lose.store(29, SeqCst);
        let download = recorder
            .download(recording.clone(), directory.path().to_str().unwrap().into())
            .await;
        let partial: Vec<_> = std::fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().metadata().unwrap().len())
            .collect();
        let status = recorder.status().await;
        assert!(
            download.is_ok() && status.is_ok(),
            "download: {:?}\nstatus: {:?}\nfiles: {partial:?} of {} bytes",
            download.map(|_| ()),
            status.map(|_| ()),
            recording.bytes
        );
    });
}

/// `Status::name` is "the name that the owner gave the recorder", and "absent
/// fields were not reported".
#[test]
fn an_unread_name_is_not_reported_as_the_owners_name() {
    block_on(async {
        let bench = Bench::new(Options::default()).await;
        let (recorder, plaud) = bench.plaud().await;
        plaud.set_name("Desk".into()).await.unwrap();
        bench
            .air
            .with(|recorder, _| recorder.fail_command(108, CommandFault::LoseReply));
        let name = recorder.status().await.unwrap().name;
        assert!(
            matches!(name.as_deref(), None | Some("Desk")),
            "the owner named it Desk, and status says {name:?}"
        );
    });
}

/// The first account that connects owns the recorder, so an unknown owner must
/// not be risked. No recorder was seen that advertises this.
#[test]
fn an_unknown_owner_is_not_claimed_with_fail() {
    block_on(async {
        let new = Options {
            account: None,
            ..Options::default()
        };
        let (radio, client) = radio(new, true).await;
        let found = client.discover(Duration::from_secs(1)).await.unwrap();
        assert_eq!(found[0].registered, None);
        let connected = client.connect(found[0].clone(), IfUnregistered::Fail).await;
        let owner = radio
            .air
            .with(|recorder, _| recorder.account().map(str::to_owned));
        assert_eq!(
            owner, None,
            "IfUnregistered::Fail claimed it: {connected:?}"
        );
    });
}

/// Holds back the answer to the firmware query until the test releases it.
struct Slow {
    cloud: Arc<Cloud>,
    asked: Arc<AtomicBool>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl Http for Slow {
    fn send(&self, request: &Request) -> Result<Response> {
        if request.url.contains("/device/version/") {
            self.asked.store(true, SeqCst);
            let _ = self.release.lock().unwrap().recv();
        }
        self.cloud.send(request)
    }
}

#[test]
fn the_token_cancels_the_firmware_query() {
    block_on(async {
        let cloud = Cloud::new();
        let (release, blocked) = mpsc::channel();
        let asked = Arc::new(AtomicBool::new(false));
        let http = Arc::new(Slow {
            cloud: cloud.clone(),
            asked: asked.clone(),
            release: Mutex::new(blocked),
        });
        let (email, password) = Cloud::LOGIN;
        let account = sign_in_with(http, email.into(), password.into(), cloud.response_key())
            .await
            .unwrap();
        let mut bench = Bench::new(Options::default()).await;
        bench.use_account(account);
        let token = CancelToken::new();
        let plaud = plaud_recorder(bench.connected().await.with_cancel(token.clone())).unwrap();
        let answered = or(async { Some(plaud.newer_firmware().await) }, async {
            while !asked.load(SeqCst) {
                yield_now().await;
            }
            token.cancel();
            // The time limit of this check.
            async_io::Timer::after(Duration::from_secs(5)).await;
            None
        })
        .await;
        drop(release);
        assert_eq!(answered, Some(Err(RecorderError::Cancelled)));
    });
}
