use std::sync::Arc;

use recorders_core::{Clock, GattProfile, Peripheral, PlatformError, async_trait};

pub use crate::bluetooth::att::AttChannel;
use crate::bluetooth::{
    att::AttLink,
    peripheral::{Alive, Dial, Link, ManagedPeripheral},
};

/// Opens connections to one simulated recorder.
#[async_trait]
pub trait AttDialer: Send + Sync + 'static {
    /// Connects. The future may be dropped at any time.
    async fn dial(&self) -> Result<Arc<dyn AttChannel>, PlatformError>;
}

struct AttDial {
    dialer: Arc<dyn AttDialer>,
    clock: Arc<dyn Clock>,
}

#[async_trait]
impl Dial for AttDial {
    async fn open(
        &self,
        profile: &GattProfile,
        alive: Alive,
    ) -> Result<Arc<dyn Link>, PlatformError> {
        let channel = self.dialer.dial().await?;
        AttLink::open(channel, profile, self.clock.clone(), alive).await
    }

    async fn close(&self) {}
}

/// Returns a peripheral that speaks ATT over the channels of `dialer`. The time
/// limits of ATT count in `clock`, on a thread of this crate. A simulated clock must
/// not pass a deadline while the simulated recorder still works on its answer.
pub fn att_peripheral(dialer: Arc<dyn AttDialer>, clock: Arc<dyn Clock>) -> Arc<dyn Peripheral> {
    let dial = AttDial { dialer, clock };
    Arc::new(ManagedPeripheral::new(dial, Arc::default()))
}
