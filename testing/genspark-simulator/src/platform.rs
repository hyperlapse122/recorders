use std::{
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use event_listener::{Event, EventListener};
use futures_lite::future::or;
use recorders_core::{
    Advertisement, Bluetooth, Clock, GattProfile, Hotspot, HotspotAccess, ManufacturerData,
    Peripheral, PlatformError, WriteKind, async_trait,
};

use crate::{
    AccessPoint, Action, Note, Options, TEST_PASSWORD, TEST_SSID,
    model::{Entry, take},
    wifi::lock,
};

type Hook = Box<dyn FnOnce(&mut Note) + Send>;
type Result<T> = std::result::Result<T, PlatformError>;

/// How the simulated computer or phone behaves.
#[derive(Clone, Debug, Default)]
pub struct Network {
    /// Splits every notification into pieces of this many bytes.
    pub piece: Option<usize>,
    /// Puts notifications that wait together into one, up to this many bytes.
    pub merge: Option<usize>,
    /// How many of the next attempts to connect fail.
    pub failed_connects: usize,
    /// Why the platform cannot join the access point.
    pub join_error: Option<String>,
    /// Never finishes joining.
    pub join_hangs: bool,
    /// Why the platform cannot return to the previous network.
    pub leave_error: Option<String>,
    /// Whether the device is on the recorder's network.
    pub is_joined: bool,
}

struct Shared {
    note: Arc<Mutex<Note>>,
    network: Mutex<Network>,
    /// What is left of split or merged notifications.
    received: Mutex<Vec<u8>>,
    /// What to do when a command arrives over Bluetooth.
    hooks: Mutex<Vec<(String, Hook)>>,
    clock: Arc<dyn Clock>,
    changed: Event,
    connects: AtomicU32,
    leaves: AtomicU32,
}

/// A simulated recorder with a computer or phone next to it.
///
/// It implements the platform traits of `recorders-core`. Clones share the
/// recorder. Use a clock of real time when the driver may join the access
/// point, because a `ManualClock` does not wait for its TCP socket.
#[derive(Clone)]
pub struct Simulator(Arc<Shared>);

impl fmt::Debug for Simulator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Simulator").finish_non_exhaustive()
    }
}

impl Simulator {
    /// Starts a recorder on the clock that the `RecorderClient` uses.
    pub fn new(options: Options, clock: Arc<dyn Clock>) -> Self {
        Self(Arc::new(Shared {
            note: Arc::new(Mutex::new(Note::new(options))),
            network: Mutex::default(),
            received: Mutex::default(),
            hooks: Mutex::default(),
            clock,
            changed: Event::new(),
            connects: AtomicU32::default(),
            leaves: AtomicU32::default(),
        }))
    }

    /// Looks at the recorder, or changes it.
    pub fn note<T>(&self, use_it: impl FnOnce(&mut Note) -> T) -> T {
        let result = {
            let mut note = lock(&self.0.note);
            note.advance(self.0.clock.now());
            use_it(&mut note)
        };
        self.0.changed.notify(usize::MAX);
        result
    }

    /// Looks at the simulated computer or phone, or changes it.
    pub fn network<T>(&self, use_it: impl FnOnce(&mut Network) -> T) -> T {
        let mut network = self
            .0
            .network
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        use_it(&mut network)
    }

    /// Calls `hook` once, right after the recorder handled a command that arrived
    /// over Bluetooth and starts with `command`.
    pub fn when(&self, command: &str, hook: impl FnOnce(&mut Note) + Send + 'static) {
        let mut hooks = self
            .0
            .hooks
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        hooks.push((format!("*APP#{command}"), Box::new(hook)));
    }

    /// Presses the recorder's button.
    pub fn press(&self, action: Action) {
        self.note(|note| note.press(action));
    }

    /// Waits until the recorder is in some state.
    pub async fn until(&self, is_reached: impl Fn(&Note) -> bool) {
        loop {
            let changed = self.0.changed.listen();
            if self.note_quietly(|note| is_reached(note)) {
                return;
            }
            self.change(changed).await;
        }
    }

    /// The commands that arrived over Bluetooth and Wi-Fi and start this way.
    pub fn commands(&self, start: &str) -> Vec<String> {
        self.note_quietly(|note| {
            let commands = note.log().filter_map(|entry| match entry {
                Entry::Command(command) | Entry::WifiCommand(command) => Some(command),
                _ => None,
            });
            commands
                .filter(|command| command.starts_with(start))
                .cloned()
                .collect()
        })
    }

    /// How often the platform was asked to connect.
    pub fn connects(&self) -> u32 {
        self.0.connects.load(Ordering::SeqCst)
    }

    /// How often the platform was asked to return to the previous network.
    pub fn leaves(&self) -> u32 {
        self.0.leaves.load(Ordering::SeqCst)
    }

    /// Like `note`, but does not wake anyone.
    fn note_quietly<T>(&self, use_it: impl FnOnce(&mut Note) -> T) -> T {
        let mut note = lock(&self.0.note);
        note.advance(self.0.clock.now());
        use_it(&mut note)
    }

    /// Waits until something may have changed. The access point's threads do not
    /// tell, so look again after a moment while it is on.
    async fn change(&self, changed: EventListener) {
        let deadline = self.note_quietly(|note| {
            let poll = note
                .is_wifi_on()
                .then(|| self.0.clock.now() + Duration::from_millis(50));
            note.next_deadline().into_iter().chain(poll).min()
        });
        let due = async {
            match deadline {
                Some(deadline) => self.0.clock.sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };
        or(changed, due).await;
    }

    fn take_notification(&self) -> Option<Result<Vec<u8>>> {
        let (piece, merge) = self.network(|network| (network.piece, network.merge));
        let mut received = self
            .0
            .received
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.note_quietly(|note| {
            let limit = merge.unwrap_or(1);
            while received.len() < limit
                && let Some(data) = note.next_notification()
            {
                received.extend(data);
            }
            if received.is_empty() {
                return (!note.is_connected()).then_some(Err(PlatformError::Disconnected));
            }
            let length = piece.or(merge).unwrap_or(received.len());
            let length = length.min(received.len());
            Some(Ok(received.drain(..length).collect()))
        })
    }
}

fn failed(reason: &str) -> PlatformError {
    PlatformError::Failed {
        reason: reason.into(),
    }
}

#[async_trait]
impl Bluetooth for Simulator {
    async fn scan(&self, _: Vec<String>, duration: Duration) -> Result<Vec<Advertisement>> {
        self.0
            .clock
            .sleep_until(self.0.clock.now() + duration)
            .await;
        let Some(data) = self.note(|note| note.advertisement()) else {
            return Ok(Vec::new());
        };
        Ok(vec![Advertisement {
            peripheral: "simulated-note".into(),
            name: Some("SecondBrain Note".into()),
            manufacturer_data: vec![ManufacturerData {
                company: u16::from_le_bytes([data[0], data[1]]),
                data: data[2..].to_vec(),
            }],
            rssi: Some(-60),
        }])
    }

    fn peripheral(&self, _: String) -> Result<Arc<dyn Peripheral>> {
        Ok(Arc::new(self.clone()))
    }
}

#[async_trait]
impl Peripheral for Simulator {
    async fn connect(&self, _: GattProfile) -> Result<()> {
        self.0.connects.fetch_add(1, Ordering::SeqCst);
        if self.network(|network| take(&mut network.failed_connects)) {
            return Err(failed("the recorder is not in range"));
        }
        if !self.note(Note::connect) {
            return Err(failed("the recorder does not answer"));
        }
        self.0
            .received
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
        Ok(())
    }

    async fn disconnect(&self) -> Result<()> {
        self.note(Note::disconnect);
        Ok(())
    }

    async fn max_write(&self, _: WriteKind) -> Result<u32> {
        Ok(self.note(|note| note.options.max_write) as u32)
    }

    async fn write(&self, data: Vec<u8>, _: WriteKind) -> Result<()> {
        let note = Arc::downgrade(&self.0.note);
        let is_open = self.note(|recorder| {
            let is_open = recorder.is_connected();
            recorder.write(&data, || AccessPoint::open(note));
            let mut hooks = self
                .0
                .hooks
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let hook = hooks
                .iter()
                .position(|(command, _)| data.starts_with(command.as_bytes()));
            if let Some(hook) = hook {
                (hooks.remove(hook).1)(recorder);
            }
            is_open
        });
        if is_open {
            Ok(())
        } else {
            Err(PlatformError::Disconnected)
        }
    }

    async fn receive(&self) -> Result<Vec<u8>> {
        loop {
            let changed = self.0.changed.listen();
            if let Some(result) = self.take_notification() {
                return result;
            }
            self.change(changed).await;
        }
    }

    async fn read(&self, _: String, characteristic: String) -> Result<Vec<u8>> {
        if !self.note(|note| note.is_connected()) {
            return Err(PlatformError::Disconnected);
        }
        match characteristic.as_str() {
            "06068d3c-6b97-11ef-b864-0243ac120002" => {
                Ok(self.note(|note| note.information()).into_bytes())
            }
            "00002a19-0000-1000-8000-00805f9b34fb" => Ok(vec![self.note(|note| note.battery)]),
            _ => Err(failed("that characteristic cannot be read")),
        }
    }
}

#[async_trait]
impl Hotspot for Simulator {
    async fn join(&self, access: Arc<HotspotAccess>) -> Result<()> {
        let network = self.network(|network| network.clone());
        if network.join_hangs {
            std::future::pending::<()>().await;
        }
        if let Some(reason) = network.join_error {
            return Err(failed(&reason));
        }
        if access.ssid() != TEST_SSID || access.password() != TEST_PASSWORD {
            return Err(failed("the password is wrong"));
        }
        self.network(|network| network.is_joined = true);
        Ok(())
    }

    async fn leave(&self) -> Result<()> {
        self.0.leaves.fetch_add(1, Ordering::SeqCst);
        self.network(|network| {
            if let Some(reason) = &network.leave_error {
                return Err(failed(reason));
            }
            network.is_joined = false;
            Ok(())
        })
    }
}
