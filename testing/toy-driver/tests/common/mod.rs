//! A platform implementation in Rust over the simulated recorder.

#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

use std::{
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};

use event_listener::Event as Signal;
use futures_lite::future::or;
use recorders_core::{
    Advertisement, Bluetooth, Clock, Event, GattProfile, Hotspot, HotspotAccess, IfUnregistered,
    ManualClock, ManufacturerData, Peripheral, PlatformError, Recorder, RecorderClient, Recording,
    Result, SystemClock, VerifiedCopy, WriteKind, async_trait,
};
use tempfile::TempDir;
use toy_driver::toy_driver;
use toy_simulator::ToySimulator;

#[derive(Default)]
struct Gate {
    /// The start of the notification to hold back, and how many to let pass.
    wanted: Option<(&'static str, usize)>,
    holding: bool,
}

pub(crate) struct Platform {
    pub(crate) sim: Arc<ToySimulator>,
    gate: Mutex<Gate>,
    changed: Signal,
    pub(crate) never_connects: AtomicBool,
    pub(crate) hangs: AtomicBool,
    pub(crate) panics: AtomicBool,
    pub(crate) leave_fails: AtomicBool,
    pub(crate) leaves: AtomicU32,
}

impl Platform {
    /// Holds one notification back until `release`.
    pub(crate) fn hold(&self, start: &'static str, after: usize) {
        self.gate.lock().unwrap().wanted = Some((start, after));
    }

    pub(crate) fn release(&self) {
        self.gate.lock().unwrap().holding = false;
        self.changed.notify(usize::MAX);
    }

    pub(crate) async fn holding(&self) {
        self.until(|| self.gate.lock().unwrap().holding).await;
    }

    pub(crate) fn press_button(&self) {
        self.sim.press_button();
        self.changed.notify(usize::MAX);
    }

    async fn hang(&self) {
        if self.hangs.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
    }

    async fn until(&self, ready: impl Fn() -> bool) {
        loop {
            let changed = self.changed.listen();
            if ready() {
                return;
            }
            changed.await;
        }
    }
}

struct Air(Arc<Platform>);

#[async_trait]
impl Bluetooth for Air {
    async fn scan(
        &self,
        _: Vec<String>,
        _: Duration,
    ) -> std::result::Result<Vec<Advertisement>, PlatformError> {
        self.0.hang().await;
        Ok(vec![Advertisement {
            peripheral: "toy".into(),
            name: None,
            manufacturer_data: vec![ManufacturerData {
                company: 0xffff,
                data: self.0.sim.advertisement(),
            }],
            rssi: Some(-40),
        }])
    }

    fn peripheral(&self, _: String) -> std::result::Result<Arc<dyn Peripheral>, PlatformError> {
        Ok(Arc::new(Air(self.0.clone())))
    }
}

#[async_trait]
impl Peripheral for Air {
    async fn connect(&self, _: GattProfile) -> std::result::Result<(), PlatformError> {
        if self.0.never_connects.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        if self.0.sim.connect() {
            Ok(())
        } else {
            Err(PlatformError::Disconnected)
        }
    }

    async fn disconnect(&self) -> std::result::Result<(), PlatformError> {
        self.0.hang().await;
        self.0.sim.disconnect();
        self.0.changed.notify(usize::MAX);
        Ok(())
    }

    async fn max_write(&self, _: WriteKind) -> std::result::Result<u32, PlatformError> {
        Ok(180)
    }

    async fn write(&self, data: Vec<u8>, _: WriteKind) -> std::result::Result<(), PlatformError> {
        self.0.hang().await;
        self.0.sim.write(data);
        self.0.changed.notify(usize::MAX);
        Ok(())
    }

    async fn receive(&self) -> std::result::Result<Vec<u8>, PlatformError> {
        loop {
            let changed = self.0.changed.listen();
            if let Some(data) = self.0.sim.next_notification() {
                let held = {
                    let mut gate = self.0.gate.lock().unwrap();
                    match &mut gate.wanted {
                        Some((start, 0)) if data.starts_with(start.as_bytes()) => {
                            gate.wanted = None;
                            gate.holding = true;
                        }
                        Some((start, after)) if data.starts_with(start.as_bytes()) => *after -= 1,
                        _ => {}
                    }
                    gate.holding
                };
                if held {
                    self.0.changed.notify(usize::MAX);
                    self.0.until(|| !self.0.gate.lock().unwrap().holding).await;
                }
                return Ok(data);
            }
            if !self.0.sim.is_connected() {
                return Err(PlatformError::Disconnected);
            }
            changed.await;
        }
    }

    async fn read(&self, _: String, _: String) -> std::result::Result<Vec<u8>, PlatformError> {
        assert!(!self.0.panics.load(Ordering::SeqCst), "requested panic");
        Ok(vec![self.0.sim.battery()])
    }
}

#[async_trait]
impl Hotspot for Air {
    async fn join(&self, access: Arc<HotspotAccess>) -> std::result::Result<(), PlatformError> {
        if self.0.sim.join(access.ssid(), access.password()) {
            Ok(())
        } else {
            Err(PlatformError::Failed {
                reason: "wrong password".into(),
            })
        }
    }

    async fn leave(&self) -> std::result::Result<(), PlatformError> {
        self.0.sim.leave();
        self.0.leaves.fetch_add(1, Ordering::SeqCst);
        if self.0.leave_fails.load(Ordering::SeqCst) {
            return Err(PlatformError::Failed {
                reason: "home network is gone".into(),
            });
        }
        Ok(())
    }
}

/// One simulated recorder, one client, and an empty directory.
pub(crate) struct Bench {
    pub(crate) platform: Arc<Platform>,
    pub(crate) client: Arc<RecorderClient>,
    pub(crate) directory: TempDir,
}

impl Bench {
    pub(crate) fn simulated_time(registered: bool) -> (Self, ManualClock) {
        let clock = ManualClock::default();
        let bench = Self::new(registered, false, Arc::new(clock.clone()));
        (bench, clock)
    }

    pub(crate) fn real_time(wifi: bool) -> Self {
        Self::new(true, wifi, Arc::new(SystemClock::default()))
    }

    fn new(registered: bool, wifi: bool, clock: Arc<dyn Clock>) -> Self {
        let platform = Arc::new(Platform {
            sim: ToySimulator::new(registered, 100_000),
            gate: Mutex::default(),
            changed: Signal::new(),
            never_connects: AtomicBool::default(),
            hangs: AtomicBool::default(),
            panics: AtomicBool::default(),
            leave_fails: AtomicBool::default(),
            leaves: AtomicU32::default(),
        });
        let hotspot = wifi.then(|| Arc::new(Air(platform.clone())) as Arc<dyn Hotspot>);
        let client = RecorderClient::with_clock(
            Arc::new(Air(platform.clone())),
            hotspot,
            vec![toy_driver("1234".into())],
            clock,
        );
        Self {
            platform,
            client,
            directory: tempfile::tempdir().unwrap(),
        }
    }

    pub(crate) fn sim(&self) -> &ToySimulator {
        &self.platform.sim
    }

    pub(crate) async fn connect(&self, policy: IfUnregistered) -> Result<Arc<Recorder>> {
        let found = self.client.discover(Duration::from_secs(1)).await?;
        self.client.connect(found[0].clone(), policy).await
    }

    pub(crate) async fn connected(&self) -> Arc<Recorder> {
        self.connect(IfUnregistered::Fail).await.unwrap()
    }

    pub(crate) fn path(&self) -> String {
        self.directory.path().to_str().unwrap().into()
    }

    pub(crate) async fn copy(&self, recorder: &Recorder) -> Arc<VerifiedCopy> {
        let recording = first(recorder).await;
        let download = recorder.download(recording, self.path()).await;
        download.unwrap().copy()
    }

    /// Runs `call` until the platform holds a notification back, then drops it.
    pub(crate) async fn drop_while_holding<T: std::fmt::Debug>(
        &self,
        call: impl Future<Output = Result<T>>,
    ) {
        let finished = or(async { Some(call.await) }, async {
            self.platform.holding().await;
            None
        })
        .await;
        assert!(finished.is_none(), "finished with {finished:?}");
    }

    /// The only file that ends in `extension`.
    pub(crate) fn file(&self, extension: &str) -> std::path::PathBuf {
        let files = std::fs::read_dir(self.directory.path()).unwrap();
        let mut found = files
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|found| found == extension));
        let path = found.next().unwrap();
        assert!(found.next().is_none());
        path
    }

    pub(crate) fn sent(&self, start: &str) -> Vec<String> {
        let mut log = self.sim().log();
        log.retain(|command| command.starts_with(start));
        log
    }
}

pub(crate) async fn first(recorder: &Recorder) -> Recording {
    recorder.recordings().await.unwrap().remove(0)
}

/// Skips events until one matches.
pub(crate) async fn event(recorder: &Recorder, wanted: impl Fn(&Event) -> bool) -> Event {
    loop {
        let event = recorder.next_event().await.unwrap();
        if wanted(&event) {
            return event;
        }
    }
}
