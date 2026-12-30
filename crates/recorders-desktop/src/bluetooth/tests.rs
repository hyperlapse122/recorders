use std::collections::VecDeque;

use futures_lite::future::{block_on, or, poll_once};
use recorders_core::{Clock, SystemClock, WriteKind};
use tokio::sync::{Notify, mpsc};

use super::*;
use crate::runtime::Stop;

/// A radio that logs what the crate asks for.
#[derive(Default)]
struct Fake {
    state: Arc<State>,
}

#[derive(Default)]
struct State {
    log: Mutex<Vec<String>>,
    /// The news of a scan, one entry for each `next`.
    news: Mutex<VecDeque<Result<Vec<Advertisement>, PlatformError>>>,
    known: Mutex<Vec<String>>,
    start_stuck: Mutex<bool>,
    start_error: Mutex<Option<PlatformError>>,
    stop_error: Mutex<Option<PlatformError>>,
    open_stuck: Mutex<bool>,
    open_error: Mutex<Option<PlatformError>>,
    /// Holds back the end of `close`.
    closing: Mutex<Option<Arc<Notify>>>,
    /// Ends the current link.
    link: Mutex<Option<Stop>>,
}

impl State {
    fn note(&self, what: impl Into<String>) {
        lock(&self.log).push(what.into());
    }

    fn log(&self) -> Vec<String> {
        lock(&self.log).clone()
    }

    fn wait_for(&self, what: &str) {
        let limit = Instant::now() + Duration::from_secs(20);
        while !self.log().iter().any(|entry| entry == what) {
            assert!(Instant::now() < limit, "no {what} in {:?}", self.log());
            std::thread::yield_now();
        }
    }
}

struct FakeScan(Arc<State>);

#[async_trait]
impl Scan for FakeScan {
    async fn next(&mut self) -> Result<Vec<Advertisement>, PlatformError> {
        let news = lock(&self.0.news).pop_front();
        match news {
            Some(news) => news,
            None => std::future::pending().await,
        }
    }
}

struct FakeLink {
    stop: Mutex<Option<Stop>>,
    notifications: tokio::sync::Mutex<mpsc::UnboundedReceiver<Vec<u8>>>,
}

#[async_trait]
impl Link for FakeLink {
    fn max_write(&self, _: WriteKind) -> Result<usize, PlatformError> {
        Ok(20)
    }

    async fn write(&self, _: Vec<u8>, _: WriteKind) -> Result<(), PlatformError> {
        Ok(())
    }

    async fn read(&self, _: &str, _: &str) -> Result<Vec<u8>, PlatformError> {
        Ok(Vec::new())
    }

    async fn receive(&self) -> Result<Vec<u8>, PlatformError> {
        let mut notifications = self.notifications.lock().await;
        notifications
            .recv()
            .await
            .ok_or(PlatformError::Disconnected)
    }

    fn stop(&self) {
        lock(&self.stop).take();
    }
}

#[async_trait]
impl Radio for Fake {
    async fn ready(&self) -> Result<(), PlatformError> {
        Ok(())
    }

    async fn start_scan(&self) -> Result<Box<dyn Scan>, PlatformError> {
        self.state.note("start");
        if *lock(&self.state.start_stuck) {
            std::future::pending::<()>().await;
        }
        match lock(&self.state.start_error).take() {
            Some(error) => Err(error),
            None => Ok(Box::new(FakeScan(self.state.clone()))),
        }
    }

    async fn stop_scan(&self) -> Result<(), PlatformError> {
        self.state.note("stop");
        lock(&self.state.stop_error).take().map_or(Ok(()), Err)
    }

    async fn is_known(&self, peripheral: &str) -> bool {
        lock(&self.state.known)
            .iter()
            .any(|known| known == peripheral)
    }

    async fn open(
        &self,
        peripheral: &str,
        _: &GattProfile,
        alive: Alive,
    ) -> Result<Arc<dyn Link>, PlatformError> {
        self.state.note(format!("open {peripheral}"));
        if *lock(&self.state.open_stuck) {
            std::future::pending::<()>().await;
        }
        if let Some(error) = lock(&self.state.open_error).take() {
            return Err(error);
        }
        let (stop, stopped) = runtime::stop();
        let (lost, link_lost) = runtime::stop();
        *lock(&self.state.link) = Some(lost);
        let (sender, notifications) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let _alive = alive;
            let _sender = sender;
            tokio::select! {
                _ = stopped => (),
                _ = link_lost => (),
            }
        });
        Ok(Arc::new(FakeLink {
            stop: Mutex::new(Some(stop)),
            notifications: tokio::sync::Mutex::new(notifications),
        }))
    }

    async fn close(&self, peripheral: &str) {
        self.state.note(format!("closing {peripheral}"));
        let closing = lock(&self.state.closing).clone();
        if let Some(closing) = closing {
            closing.notified().await;
        }
        self.state.note(format!("closed {peripheral}"));
    }
}

fn desktop() -> (Arc<State>, DesktopBluetooth<Fake>) {
    let fake = Fake::default();
    (fake.state.clone(), DesktopBluetooth(Air::new(fake)))
}

fn heard(peripheral: &str, rssi: i16) -> Advertisement {
    Advertisement {
        peripheral: peripheral.into(),
        name: None,
        manufacturer_data: Vec::new(),
        rssi: Some(rssi),
    }
}

fn profile() -> GattProfile {
    GattProfile {
        service: String::new(),
        notify: String::new(),
        write: String::new(),
    }
}

/// Polls like the core: from a thread without an async runtime.
fn run<T>(future: impl Future<Output = T>) -> T {
    let clock = SystemClock::default();
    let limit = clock.sleep_until(Duration::from_secs(20));
    block_on(or(future, async {
        limit.await;
        panic!("the test hangs")
    }))
}

const SHORT: Duration = Duration::from_millis(30);
const LONG: Duration = Duration::from_secs(600);

#[test]
fn a_scan_returns_each_peripheral_once_with_its_latest_state() {
    let (state, bluetooth) = desktop();
    lock(&state.news).extend([
        Ok(vec![heard("b", -80), heard("a", -50)]),
        Ok(vec![heard("b", -40)]),
    ]);
    // The recorders of some drivers advertise no service, so nothing is filtered.
    let found = run(bluetooth.scan(vec!["1910".into()], SHORT)).unwrap();
    assert_eq!(found, [heard("a", -50), heard("b", -40)]);
    assert_eq!(state.log(), ["start", "stop"]);
}

#[test]
fn a_dropped_scan_stops_before_the_next_one_starts() {
    for stuck in [true, false] {
        let (state, bluetooth) = desktop();
        *lock(&state.start_stuck) = stuck;
        run(async {
            let mut scan = bluetooth.scan(Vec::new(), LONG);
            assert_eq!(poll_once(&mut scan).await, None);
            state.wait_for("start");
            // This one waits for its turn, and leaves without having started.
            let mut waiting = bluetooth.scan(Vec::new(), LONG);
            assert_eq!(poll_once(&mut waiting).await, None);
            drop(waiting);
            drop(scan);
            state.wait_for("stop");
            *lock(&state.start_stuck) = false;
            bluetooth.scan(Vec::new(), SHORT).await.unwrap();
        });
        assert_eq!(state.log(), ["start", "stop", "start", "stop"]);
    }
}

#[test]
fn a_scan_that_fails_is_stopped_and_a_scan_that_keeps_running_is_an_error() {
    let (state, bluetooth) = desktop();
    let error = failed("synthetic");
    *lock(&state.start_error) = Some(error.clone());
    assert_eq!(run(bluetooth.scan(Vec::new(), LONG)), Err(error.clone()));
    lock(&state.news).push_back(Err(error.clone()));
    assert_eq!(run(bluetooth.scan(Vec::new(), LONG)), Err(error.clone()));
    *lock(&state.stop_error) = Some(error.clone());
    assert_eq!(run(bluetooth.scan(Vec::new(), SHORT)), Err(error));
    assert_eq!(
        state.log(),
        ["start", "stop", "start", "stop", "start", "stop"]
    );
}

#[test]
fn connect_scans_for_a_forgotten_peripheral_until_it_is_heard() {
    let (state, bluetooth) = desktop();
    lock(&state.news).extend([
        Ok(vec![heard("other", -50)]),
        Ok(vec![heard("wanted", -50)]),
    ]);
    let peripheral = bluetooth.peripheral("wanted".into()).unwrap();
    let start = Instant::now();
    run(peripheral.connect(profile())).unwrap();
    assert!(start.elapsed() < CONTROL);
    assert_eq!(state.log(), ["start", "stop", "open wanted"]);
    run(peripheral.disconnect()).unwrap();

    lock(&state.known).push("wanted".into());
    lock(&state.log).clear();
    run(peripheral.connect(profile())).unwrap();
    assert_eq!(state.log(), ["open wanted"]);
}

#[test]
fn a_connect_that_is_dropped_stops_its_scan_or_closes_its_link() {
    for known in [false, true] {
        let (state, bluetooth) = desktop();
        *lock(&state.open_stuck) = true;
        if known {
            lock(&state.known).push("x".into());
        }
        let peripheral = bluetooth.peripheral("x".into()).unwrap();
        run(async {
            let mut connect = peripheral.connect(profile());
            assert_eq!(poll_once(&mut connect).await, None);
            state.wait_for(if known { "open x" } else { "start" });
            drop(connect);
        });
        state.wait_for("closed x");
        if !known {
            state.wait_for("stop");
        }
        assert!(run(peripheral.receive()).is_err());
    }
}

#[test]
fn a_failed_connect_answers_after_the_link_is_closed() {
    let (state, bluetooth) = desktop();
    lock(&state.known).push("x".into());
    *lock(&state.open_error) = Some(failed("synthetic"));
    let peripheral = bluetooth.peripheral("x".into()).unwrap();
    let result = run(peripheral.connect(profile()));
    assert_eq!(result, Err(failed("synthetic")));
    assert_eq!(state.log(), ["open x", "closing x", "closed x"]);
}

#[test]
fn a_new_link_waits_until_an_abandoned_one_is_closed() {
    let (state, bluetooth) = desktop();
    lock(&state.known).extend(["x".into(), "y".into()]);
    let closing = Arc::new(Notify::new());
    *lock(&state.closing) = Some(closing.clone());
    let abandoned = bluetooth.peripheral("x".into()).unwrap();
    run(abandoned.connect(profile())).unwrap();
    drop(abandoned);
    state.wait_for("closing x");

    // The core asks for a new object for each link.
    let next = bluetooth.peripheral("x".into()).unwrap();
    let other = bluetooth.peripheral("y".into()).unwrap();
    run(async {
        let mut connect = next.connect(profile());
        assert_eq!(poll_once(&mut connect).await, None);
        // Another recorder does not wait.
        other.connect(profile()).await.unwrap();
        assert_eq!(state.log(), ["open x", "closing x", "open y"]);
        closing.notify_one();
        connect.await.unwrap();
    });
    assert_eq!(state.log()[3..5], ["closed x", "open x"]);
}

#[test]
fn disconnecting_a_lost_link_does_not_wait_for_a_newer_one() {
    let (state, bluetooth) = desktop();
    lock(&state.known).push("x".into());
    let lost = bluetooth.peripheral("x".into()).unwrap();
    let newer = bluetooth.peripheral("x".into()).unwrap();
    run(async {
        lost.connect(profile()).await.unwrap();
        lock(&state.link).take();
        newer.connect(profile()).await.unwrap();
        lost.disconnect().await.unwrap();
        assert_eq!(poll_once(newer.receive()).await, None);
    });
}

#[test]
fn a_lost_link_is_closed_and_can_be_opened_again() {
    let (state, bluetooth) = desktop();
    lock(&state.known).push("x".into());
    let peripheral = bluetooth.peripheral("x".into()).unwrap();
    run(async {
        peripheral.connect(profile()).await.unwrap();
        lock(&state.link).take();
        let ended = peripheral.receive().await;
        assert_eq!(ended, Err(PlatformError::Disconnected));
        state.wait_for("closed x");
        peripheral.connect(profile()).await.unwrap();
        peripheral.disconnect().await.unwrap();
    });
    assert_eq!(state.log()[3..], ["open x", "closing x", "closed x"]);
}

#[test]
fn a_short_scan_does_not_wait_for_a_long_one() {
    let (state, bluetooth) = desktop();
    block_on(async {
        let mut long = std::pin::pin!(bluetooth.scan(Vec::new(), Duration::from_secs(30)));
        assert!(poll_once(long.as_mut()).await.is_none());
        state.wait_for("start");
        let short = bluetooth.scan(Vec::new(), Duration::from_millis(50)).await;
        assert_eq!(short, Ok(Vec::new()));
        // It neither stopped the long one nor started another.
        assert!(poll_once(long.as_mut()).await.is_none());
        assert_eq!(state.log(), ["start"]);
    });
    state.wait_for("stop");
}

#[test]
fn a_failure_of_the_radio_ends_every_scan() {
    let (state, bluetooth) = desktop();
    lock(&state.news).push_back(Err(failed("off")));
    let air = bluetooth.0.clone();
    // The scan waits for its turn until both callers listen.
    let turn = air.scanning.try_lock().unwrap();
    block_on(async {
        let mut first = std::pin::pin!(bluetooth.scan(Vec::new(), Duration::from_secs(30)));
        let mut second = std::pin::pin!(bluetooth.scan(Vec::new(), Duration::from_secs(30)));
        assert!(poll_once(first.as_mut()).await.is_none());
        assert!(poll_once(second.as_mut()).await.is_none());
        let listeners = || {
            lock(&air.shared_scan)
                .as_ref()
                .map_or(0, |scan| scan.listeners.len())
        };
        while listeners() < 2 {
            std::thread::yield_now();
        }
        drop(turn);
        assert_eq!(first.await, Err(failed("off")));
        assert_eq!(second.await, Err(failed("off")));
    });
}
