use std::{future::Future, io, pin::Pin, sync::Arc, time::Duration};

use recorders_core::{Advertisement, Bluetooth, Clock, Peripheral, PlatformError, async_trait};
use recorders_desktop::testing::{AttChannel, AttDialer, att_peripheral};

use crate::{
    advertiser::Advertiser,
    air::{Air, Link},
};

/// How long the firmware may take to confirm a goodbye.
const CLOSE: Duration = Duration::from_secs(2);

/// The computer or phone at the other end of the radio model.
///
/// It answers the link layer and L2CAP signaling of the firmware, and carries
/// ATT for the GATT client of `recorders-desktop`. Give the same value to
/// `RecorderClient::with_clock` as the Bluetooth adapter and as the clock,
/// because every time limit has to count in the time of the board.
///
/// Dropping it closes the socket. The board then runs freely.
pub struct Central(Air);

impl Central {
    /// Connects to the port of [`Run::Radio`](crate::Run::Radio), which opens a
    /// moment after the emulator started.
    pub fn new(port: u16) -> io::Result<Self> {
        Air::open(port).map(Self)
    }

    /// Breaks the connection without a goodbye, as when the phone goes out of
    /// range. The firmware notices it when its supervision timeout ends.
    pub fn lose(&self) {
        self.0.cut();
    }
}

impl Drop for Central {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl Clock for Central {
    fn now(&self) -> Duration {
        self.0.now()
    }

    fn sleep_until(&self, deadline: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        self.0.sleep_until(deadline)
    }
}

#[async_trait]
impl Bluetooth for Central {
    /// Ends early when it heard the recorder, because there is only one.
    async fn scan(
        &self,
        _: Vec<String>,
        duration: Duration,
    ) -> Result<Vec<Advertisement>, PlatformError> {
        self.0.state().heard = Advertiser::default();
        let deadline = self.0.now() + duration;
        self.0
            .until(|state| {
                if let Some(found) = state.heard.complete() {
                    return Some(Ok(vec![found]));
                }
                if state.is_closed() {
                    return Some(Err(PlatformError::Failed {
                        reason: "the emulator ended".into(),
                    }));
                }
                (state.now() >= deadline).then(|| Ok(Vec::new()))
            })
            .await
    }

    fn peripheral(&self, peripheral: String) -> Result<Arc<dyn Peripheral>, PlatformError> {
        let dialer = Dialer {
            air: self.0.clone(),
            peripheral,
        };
        Ok(att_peripheral(Arc::new(dialer), Arc::new(self.0.clone())))
    }
}

struct Dialer {
    air: Air,
    peripheral: String,
}

#[async_trait]
impl AttDialer for Dialer {
    async fn dial(&self) -> Result<Arc<dyn AttChannel>, PlatformError> {
        let limit = self.air.now() + CLOSE;
        self.air
            .until(|state| (!state.has_link() || state.now() >= limit).then_some(()))
            .await;
        if self.air.state().has_link() {
            self.air.cut();
        }
        self.air.state().heard = Advertiser::default();
        self.air
            .until(|state| {
                if state.is_closed() {
                    return Some(Err(PlatformError::Disconnected));
                }
                (state.heard.address().as_ref() == Some(&self.peripheral)).then_some(Ok(()))
            })
            .await?;
        Ok(Arc::new(self.air.connect()?))
    }
}

#[async_trait]
impl AttChannel for Link {
    async fn send(&self, pdu: &[u8]) -> Result<(), PlatformError> {
        Self::send(self, pdu)
    }

    async fn receive(&self) -> Result<Vec<u8>, PlatformError> {
        Self::receive(self).await
    }
}
