use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use event_listener::Event;
use futures_lite::future::or;
use recorders_core::{
    Advertisement, Bluetooth, Clock, GattProfile, ManufacturerData, Peripheral, PlatformError,
    WriteKind, async_trait,
};
use recorders_plaud::testing::{COMPANY, wire};

use crate::NotePro;

/// The largest write with the smallest MTU that the recorder needs, 244.
const MAX_WRITE: usize = 241;

struct State {
    recorder: NotePro,
    /// How far [`Air::advance`] went ahead of the clock.
    ahead: Duration,
    refused_connections: u32,
    connections: u32,
    /// Notifications on their way to the phone.
    arriving: VecDeque<Vec<u8>>,
}

struct Shared {
    clock: Arc<dyn Clock>,
    start: Duration,
    state: Mutex<State>,
    changed: Event,
}

/// A place with one simulated recorder in it. It implements the platform side
/// of `recorders-core`.
#[derive(Clone)]
pub struct Air(Arc<Shared>);

impl Air {
    /// Puts a recorder next to the phone. `clock` is the clock of the client.
    pub fn new(recorder: NotePro, clock: Arc<dyn Clock>) -> Self {
        Self(Arc::new(Shared {
            start: clock.now(),
            clock,
            state: Mutex::new(State {
                recorder,
                ahead: Duration::ZERO,
                refused_connections: 0,
                connections: 0,
                arriving: VecDeque::new(),
            }),
            changed: Event::new(),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self, state: &State) -> Duration {
        self.0.clock.now().saturating_sub(self.0.start) + state.ahead
    }

    /// Does something with the recorder. Its second argument is the time.
    pub fn with<T>(&self, act: impl FnOnce(&mut NotePro, Duration) -> T) -> T {
        let mut state = self.state();
        let now = self.now(&state);
        let result = act(&mut state.recorder, now);
        drop(state);
        self.0.changed.notify(usize::MAX);
        result
    }

    /// Lets time pass for the recorder only.
    pub fn advance(&self, duration: Duration) {
        self.state().ahead += duration;
        self.0.changed.notify(usize::MAX);
    }

    /// Fails the next connection attempts at once, as some phones do.
    pub fn refuse_connections(&self, count: u32) {
        self.state().refused_connections = count;
    }

    /// How often a phone tried to connect.
    pub fn connections(&self) -> u32 {
        self.state().connections
    }
}

type Result<T> = std::result::Result<T, PlatformError>;

fn failed(reason: &str) -> PlatformError {
    PlatformError::Failed {
        reason: reason.into(),
    }
}

#[async_trait]
impl Bluetooth for Air {
    async fn scan(&self, _: Vec<String>, _: Duration) -> Result<Vec<Advertisement>> {
        let data = self.state().recorder.advertisement();
        let found = data.map(|data| Advertisement {
            peripheral: "note-pro".into(),
            name: None,
            manufacturer_data: vec![ManufacturerData {
                company: COMPANY,
                data,
            }],
            rssi: Some(-50),
        });
        Ok(found.into_iter().collect())
    }

    fn peripheral(&self, _: String) -> Result<Arc<dyn Peripheral>> {
        Ok(Arc::new(self.clone()))
    }
}

#[async_trait]
impl Peripheral for Air {
    async fn connect(&self, profile: GattProfile) -> Result<()> {
        if [&*profile.service, &*profile.notify, &*profile.write]
            != [wire::SERVICE, wire::NOTIFY, wire::WRITE]
        {
            return Err(failed("no such service"));
        }
        let mut state = self.state();
        state.connections += 1;
        if state.refused_connections > 0 {
            state.refused_connections -= 1;
            return Err(failed("GATT status 133"));
        }
        state.arriving.clear();
        let now = self.now(&state);
        if state.recorder.connect(now) {
            Ok(())
        } else {
            Err(PlatformError::Disconnected)
        }
    }

    async fn disconnect(&self) -> Result<()> {
        self.with(|recorder, now| recorder.disconnect(now));
        Ok(())
    }

    async fn max_write(&self, _: WriteKind) -> Result<u32> {
        Ok(MAX_WRITE as u32)
    }

    async fn write(&self, data: Vec<u8>, kind: WriteKind) -> Result<()> {
        if data.len() > MAX_WRITE || kind != WriteKind::WithResponse {
            return Err(failed("the recorder does not take this write"));
        }
        self.with(|recorder, now| {
            if recorder.is_connected() {
                recorder.write(now, &data);
                Ok(())
            } else {
                Err(PlatformError::Disconnected)
            }
        })
    }

    async fn receive(&self) -> Result<Vec<u8>> {
        loop {
            let changed = self.0.changed.listen();
            let next = {
                let mut state = self.state();
                let now = self.now(&state);
                if state.arriving.is_empty() {
                    let due = state.recorder.poll(now);
                    state.arriving.extend(due);
                }
                if let Some(value) = state.arriving.pop_front() {
                    return Ok(value);
                }
                if !state.recorder.is_connected() {
                    return Err(PlatformError::Disconnected);
                }
                let next = state.recorder.next_poll(now);
                next.map(|next| self.0.clock.now() + next.saturating_sub(now))
            };
            or(changed, async {
                match next {
                    Some(next) => self.0.clock.sleep_until(next).await,
                    None => std::future::pending().await,
                }
            })
            .await;
        }
    }

    async fn read(&self, _: String, _: String) -> Result<Vec<u8>> {
        // Its notify characteristic cannot be read.
        Err(failed("reading is not permitted"))
    }
}
