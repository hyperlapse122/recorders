//! A driver for the imaginary recorder of `toy-simulator`.
//!
//! It shows what a device crate has to do, and exports one feature that only
//! this device has.

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();

mod session;
mod transfer;

use std::{sync::Arc, time::Duration};

use recorders_core::{
    Advertisement, Battery, Context, DeviceDriver, DiscoveredRecorder, Driver, Identity,
    IfUnregistered, Load, Operation, Recorder, RecorderError, Result, Session as _, async_trait,
};
use session::ToySession;

/// Creates the driver. The PIN belongs to the recorder's owner.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn toy_driver(pin: String) -> Arc<Driver> {
    Driver::new(ToyDriver { pin })
}

struct ToyDriver {
    pin: String,
}

#[async_trait(?Send)]
impl DeviceDriver for ToyDriver {
    fn identify(&self, advertisement: &Advertisement) -> Option<Identity> {
        let section = advertisement
            .manufacturer_data
            .iter()
            .find(|section| section.company == 0xffff)?;
        let [b'T', registered, serial @ ..] = section.data.as_slice() else {
            return None;
        };
        Some(Identity {
            model: "Toy".into(),
            serial: String::from_utf8(serial.to_vec()).ok()?,
            registered: Some(*registered == 1),
        })
    }

    async fn connect(
        &self,
        context: Context,
        recorder: DiscoveredRecorder,
        if_unregistered: IfUnregistered,
        operation: &Operation,
    ) -> Result<Box<dyn recorders_core::Session>> {
        let register = recorder.registered == Some(false);
        if register && if_unregistered == IfUnregistered::Fail {
            return Err(RecorderError::NotRegistered);
        }
        let mut attempt = 0;
        let mut session = loop {
            match ToySession::open(&context, &recorder, &self.pin, operation).await {
                Ok(session) => break session,
                Err(RecorderError::NoReply | RecorderError::Disconnected { .. }) if attempt < 2 => {
                    attempt += 1;
                    context
                        .sleep(operation, Duration::from_secs(2 * attempt))
                        .await?;
                }
                Err(error) => return Err(error),
            }
        };
        if register && if_unregistered == IfUnregistered::Register {
            session.ask(operation, "REGISTER", "REGISTERED").await?;
        }
        Ok(Box::new(session))
    }
}

/// Reaches the device-only features. Fails with `Unsupported` for a recorder of
/// another driver.
// Not a constructor: UniFFI 0.33 does not rename the error type of one.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn toy_recorder(recorder: Arc<Recorder>) -> Result<Arc<ToyRecorder>> {
    if recorder.is::<ToySession>() {
        Ok(Arc::new(ToyRecorder(recorder)))
    } else {
        Err(RecorderError::Unsupported {
            reason: "this is not a toy recorder".into(),
        })
    }
}

/// The features that only the toy recorder has.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct ToyRecorder(Arc<Recorder>);

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl ToyRecorder {
    /// Turns its light on or off.
    pub async fn set_light(&self, on: bool) -> Result<()> {
        self.0
            .run(
                Load::Command,
                async move |session: &mut ToySession, operation: &Operation| {
                    let command = if on { "LIGHT ON" } else { "LIGHT OFF" };
                    session.ask(operation, command, command).await?;
                    Ok(())
                },
            )
            .await
    }

    /// The charge of its spare battery, when one is inserted.
    // It returns an optional type of the core, which Swift names depend on.
    pub async fn spare_battery(&self) -> Result<Option<Battery>> {
        self.0
            .run(
                Load::Command,
                async |session: &mut ToySession, operation: &Operation| {
                    Ok(session.status(operation).await?.battery)
                },
            )
            .await
    }
}
