use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    thread,
    time::Duration,
};

use event_listener::Event;
use futures_lite::future::or;
use recorders_core::{
    Advertisement, Bluetooth, Clock, GattProfile, Hotspot, HotspotAccess, ManufacturerData,
    Peripheral, PlatformError, WriteKind, async_trait,
};
use recorders_plaud::testing::{COMPANY, wire};

use crate::{NotePro, socket};

/// The largest write with the smallest MTU that the recorder needs, 244.
const MAX_WRITE: usize = 241;
/// How often the phone looks for a network that is not there yet.
const SEARCH_PAUSE: Duration = Duration::from_millis(50);

/// The phone's side of the Wi-Fi.
#[derive(Clone, Debug)]
pub struct Network {
    /// The port of the phone that the recorder dials.
    pub port: u16,
    /// The recorder dials. Without it, others can reach the phone first.
    pub is_dialed: bool,
    /// Why the phone cannot join the access point.
    pub join_error: Option<String>,
    /// Never finishes joining.
    pub join_hangs: bool,
    /// Why the phone cannot return to its earlier network.
    pub leave_error: Option<String>,
    /// The phone is on the recorder's network, or was when that went away.
    pub is_joined: bool,
    /// How often the phone left.
    pub leaves: u32,
}

struct State {
    recorder: NotePro,
    network: Network,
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
///
/// Use a clock of real time when the phone can join the access point: a
/// `ManualClock` does not wait for its TCP connection.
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
                network: Network {
                    port: 8081,
                    is_dialed: true,
                    join_error: None,
                    join_hangs: false,
                    leave_error: None,
                    is_joined: false,
                    leaves: 0,
                },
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

    /// Looks at the phone's Wi-Fi, or changes it.
    pub fn network<T>(&self, use_it: impl FnOnce(&mut Network) -> T) -> T {
        use_it(&mut self.state().network)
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

#[async_trait]
impl Hotspot for Air {
    async fn join(&self, access: Arc<HotspotAccess>) -> Result<()> {
        let network = self.network(|network| network.clone());
        if network.join_hangs {
            std::future::pending::<()>().await;
        }
        if let Some(reason) = network.join_error {
            return Err(failed(&reason));
        }
        // The phone looks for the network until it is there.
        let (name, password) = loop {
            if let Some(found) = self.with(|recorder, now| recorder.network(now)) {
                break found;
            }
            if !self.with(|recorder, _| recorder.is_wifi_on()) {
                return Err(failed("there is no such network"));
            }
            let next = self.0.clock.now() + SEARCH_PAUSE;
            self.0.clock.sleep_until(next).await;
        };
        if (access.ssid(), access.password()) != (name, password) {
            return Err(failed("the name or the password is wrong"));
        }
        self.network(|network| network.is_joined = true);
        let visit = Visit {
            air: Arc::downgrade(&self.0),
            leaves: network.leaves,
        };
        thread::spawn(move || socket::dial(&visit, network.port));
        Ok(())
    }

    async fn leave(&self) -> Result<()> {
        self.network(|network| {
            network.leaves += 1;
            if let Some(reason) = &network.leave_error {
                return Err(failed(reason));
            }
            network.is_joined = false;
            Ok(())
        })
    }
}

/// The time that the phone spends on the recorder's network.
pub(crate) struct Visit {
    air: Weak<Shared>,
    /// How often the phone had left before.
    leaves: u32,
}

impl Visit {
    /// Does something with the recorder, or returns `None` when the network is
    /// gone.
    pub(crate) fn with<T>(&self, act: impl FnOnce(&mut NotePro, Duration) -> T) -> Option<T> {
        let air = Air(self.air.upgrade()?);
        let is_joined = air.network(|network| network.is_joined && network.leaves == self.leaves);
        air.with(|recorder, now| (is_joined && recorder.is_wifi_on()).then(|| act(recorder, now)))
    }

    /// Whether the recorder dials. `None` when the network is gone.
    pub(crate) fn may_dial(&self) -> Option<bool> {
        self.with(|_, _| ())?;
        Some(Air(self.air.upgrade()?).network(|network| network.is_dialed))
    }
}
