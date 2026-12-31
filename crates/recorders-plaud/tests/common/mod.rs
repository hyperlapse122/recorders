//! One simulated recorder, its owner's account, and a client.

#![allow(dead_code)] // Each test file uses a part.

use std::{
    net::{Ipv4Addr, TcpListener},
    sync::{
        Arc,
        atomic::{AtomicU16, Ordering},
    },
    time::Duration,
};

use plaud_simulator::{Air, Cloud, NotePro, Options};
use recorders_core::{
    Clock, Event, Hotspot, IfUnregistered, ManualClock, Recorder, RecorderClient, Result,
    SystemClock,
};
use recorders_plaud::{
    PlaudAccount, PlaudRecorder, plaud_driver, plaud_recorder, testing::driver_listening_on,
};
use tempfile::TempDir;

/// Runs a test. A test that waits for something that never comes fails.
pub(crate) fn block_on<T>(test: impl Future<Output = T>) -> T {
    futures_lite::future::block_on(futures_lite::future::or(test, async {
        async_io::Timer::after(Duration::from_secs(60)).await;
        panic!("the test takes too long");
    }))
}

pub(crate) struct Bench {
    pub(crate) air: Air,
    pub(crate) cloud: Arc<Cloud>,
    pub(crate) account: Arc<PlaudAccount>,
    pub(crate) client: Arc<RecorderClient>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) directory: TempDir,
}

impl Bench {
    /// The recorder's own clock, and simulated time for everything else.
    pub(crate) async fn new(options: Options) -> Self {
        Self::with_clock(options, Arc::new(ManualClock::default())).await
    }

    /// For tests in which the recorder has to run on while nothing waits.
    pub(crate) async fn real_time() -> Self {
        Self::with_clock(Options::default(), Arc::new(SystemClock::default())).await
    }

    async fn with_clock(options: Options, clock: Arc<dyn Clock>) -> Self {
        let cloud = Cloud::new();
        let air = Air::new(NotePro::new(options), clock.clone());
        let account = cloud.sign_in().await.unwrap();
        let client = client(&air, &account, &clock);
        Self {
            air,
            cloud,
            account,
            client,
            clock,
            directory: tempfile::tempdir().unwrap(),
        }
    }

    /// A phone that can join the recorder's Wi-Fi. Transfers need real time.
    pub(crate) async fn with_wifi(options: Options, clock: Arc<dyn Clock>) -> Self {
        let mut bench = Self::with_clock(options, clock).await;
        bench.air.network(|network| network.port = free_port());
        bench.use_wifi(true);
        bench
    }

    /// Replaces the client by one that can or cannot join Wi-Fi networks.
    pub(crate) fn use_wifi(&mut self, can_join: bool) {
        self.client = if can_join {
            let port = self.air.network(|network| network.port);
            RecorderClient::with_clock(
                Arc::new(self.air.clone()),
                Some(Arc::new(self.air.clone()) as Arc<dyn Hotspot>),
                vec![driver_listening_on(self.account.clone(), port)],
                self.clock.clone(),
            )
        } else {
            client(&self.air, &self.account, &self.clock)
        };
    }

    /// Replaces the account that the driver uses.
    pub(crate) fn use_account(&mut self, account: Arc<PlaudAccount>) {
        self.client = client(&self.air, &account, &self.clock);
        self.account = account;
    }

    pub(crate) async fn connect(&self, policy: IfUnregistered) -> Result<Arc<Recorder>> {
        let found = self.client.discover(Duration::from_secs(1)).await?;
        self.client.connect(found[0].clone(), policy).await
    }

    pub(crate) async fn connected(&self) -> Arc<Recorder> {
        self.connect(IfUnregistered::Fail).await.unwrap()
    }

    pub(crate) async fn plaud(&self) -> (Arc<Recorder>, Arc<PlaudRecorder>) {
        let recorder = self.connected().await;
        let plaud = plaud_recorder(recorder.clone()).unwrap();
        (recorder, plaud)
    }

    pub(crate) fn path(&self) -> String {
        self.directory.path().to_str().unwrap().into()
    }

    /// The commands that the recorder received.
    pub(crate) fn commands(&self) -> Vec<u16> {
        self.air.with(|recorder, _| {
            let received = recorder.received().iter();
            received.map(|received| received.command).collect()
        })
    }

    pub(crate) fn count(&self, command: u16) -> usize {
        let commands = self.commands();
        commands.iter().filter(|known| **known == command).count()
    }

    /// The start offset of each Bluetooth transfer that the recorder was asked for.
    pub(crate) fn starts(&self) -> Vec<u32> {
        self.air.with(|recorder, _| {
            let received = recorder.received().iter();
            received
                .filter(|received| received.command == 28)
                .map(|received| u32::from_le_bytes(received.payload[4..8].try_into().unwrap()))
                .collect()
        })
    }
}

/// A port for one test. The system does not give these to other connections.
fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let first = std::process::id() as u16 % 100 * 100;
    loop {
        let port = 20_000 + (first + NEXT.fetch_add(1, Ordering::Relaxed)) % 10_000;
        if TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).is_ok() {
            return port;
        }
    }
}

fn client(air: &Air, account: &Arc<PlaudAccount>, clock: &Arc<dyn Clock>) -> Arc<RecorderClient> {
    RecorderClient::with_clock(
        Arc::new(air.clone()),
        None,
        vec![plaud_driver(account.clone())],
        clock.clone(),
    )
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
