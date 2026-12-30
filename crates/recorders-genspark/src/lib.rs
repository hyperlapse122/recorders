#![doc = include_str!("../README.md")]

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();

mod advertised;
mod auth;
mod live;
mod ogg;
mod protocol;
mod recorder;
mod session;
mod storage;
mod take;
mod wifi;

use std::sync::Arc;

use recorders_core::{
    Advertisement, Context, DeviceDriver, DiscoveredRecorder, Driver, Identity, IfUnregistered,
    Operation, RecorderError, Result, Session, async_trait,
};

use advertised::Advertised;
use auth::Keys;
use session::GensparkSession;

pub use auth::GensparkCredentials;
pub use live::GensparkAudio;
pub use recorder::{GensparkQuality, GensparkRecorder, genspark_recorder};

/// Creates the driver for the recorders of one owner.
///
/// Fails with `InvalidInput` when the owner id is empty or a key is malformed.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn genspark_driver(credentials: Arc<GensparkCredentials>) -> Result<Arc<Driver>> {
    let keys = Arc::new(Keys::new(&credentials)?);
    Ok(Driver::new(GensparkDriver(keys)))
}

struct GensparkDriver(Arc<Keys>);

#[async_trait(?Send)]
impl DeviceDriver for GensparkDriver {
    fn identify(&self, advertisement: &Advertisement) -> Option<Identity> {
        let advertised = Advertised::parse(advertisement)?;
        Some(Identity {
            model: "SecondBrain Note".into(),
            serial: advertised.serial,
            registered: Some(advertised.registered),
        })
    }

    async fn connect(
        &self,
        context: Context,
        recorder: DiscoveredRecorder,
        if_unregistered: IfUnregistered,
        operation: &Operation,
    ) -> Result<Box<dyn Session>> {
        let advertised = Advertised::parse(&recorder.advertisement).ok_or_else(|| {
            RecorderError::Unsupported {
                reason: "this is not a SecondBrain Note with protocol 21 or later".into(),
            }
        })?;
        let register = !advertised.registered && if_unregistered == IfUnregistered::Register;
        if !advertised.registered && if_unregistered == IfUnregistered::Fail {
            return Err(RecorderError::NotRegistered);
        }
        let peripheral = recorder.advertisement.peripheral;
        let mut session = GensparkSession::new(context, peripheral, advertised, self.0.clone());
        session.open(operation, register).await?;
        Ok(Box::new(session))
    }
}
