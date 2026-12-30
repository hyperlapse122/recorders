//! One simulated recorder, its owner's account, and a client.

#![allow(dead_code)] // Each test file uses a part.

use std::{sync::Arc, time::Duration};

use plaud_simulator::{Air, Cloud, NotePro, Options};
use recorders_core::{
    Clock, Event, IfUnregistered, ManualClock, Recorder, RecorderClient, Result, SystemClock,
};
use recorders_plaud::{PlaudAccount, PlaudRecorder, plaud_driver, plaud_recorder};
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
