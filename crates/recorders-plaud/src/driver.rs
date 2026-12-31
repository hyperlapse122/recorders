use std::sync::Arc;

use recorders_core::{
    Advertisement, Context, DeviceDriver, DiscoveredRecorder, Driver, Identity, IfUnregistered,
    Operation, RecorderError, Result, Session, async_trait,
};

use crate::{
    MODEL, PlaudAccount,
    advertisement::{Advertised, COMPANY},
    session::{PlaudSession, refused},
    wifi, wire,
};

/// Creates the driver for the Plaud Note Pro that belongs to `account`.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn plaud_driver(account: Arc<PlaudAccount>) -> Arc<Driver> {
    Driver::new(PlaudDriver {
        account,
        port: wifi::PORT,
    })
}

/// [`plaud_driver`] with another port for the recorder's Wi-Fi connection, so
/// that tests can run next to each other.
#[cfg(feature = "_testing")]
pub fn driver_listening_on(account: Arc<PlaudAccount>, port: u16) -> Arc<Driver> {
    Driver::new(PlaudDriver { account, port })
}

struct PlaudDriver {
    account: Arc<PlaudAccount>,
    /// Where the recorder connects to over Wi-Fi.
    port: u16,
}

fn advertised(advertisement: &Advertisement) -> Option<Advertised> {
    let mut sections = advertisement.manufacturer_data.iter();
    let section = sections.find(|section| section.company == COMPANY)?;
    Advertised::read(&section.data)
}

#[async_trait(?Send)]
impl DeviceDriver for PlaudDriver {
    fn identify(&self, advertisement: &Advertisement) -> Option<Identity> {
        let advertised = advertised(advertisement)?;
        Some(Identity {
            model: MODEL.into(),
            serial: advertised.serial,
            registered: advertised.bound,
        })
    }

    fn advertised_services(&self) -> Vec<String> {
        vec![wire::ADVERTISED_SERVICE.into()]
    }

    async fn connect(
        &self,
        context: Context,
        recorder: DiscoveredRecorder,
        if_unregistered: IfUnregistered,
        operation: &Operation,
    ) -> Result<Box<dyn Session>> {
        let account = &self.account;
        let serial = &recorder.serial;
        // The first account that connects becomes the owner, so there is no way
        // to connect and leave the recorder without one.
        let register = recorder.registered == Some(false);
        if register && if_unregistered != IfUnregistered::Register {
            return Err(RecorderError::NotRegistered);
        }
        if recorder.registered.is_none() && if_unregistered != IfUnregistered::Register {
            return Err(refused("it does not say whether it has an owner"));
        }
        let signature = operation.race(account.signature(serial)).await?;
        if register {
            let firmware = advertised(&recorder.advertisement).map_or(0, |found| found.firmware);
            operation.race(account.register(serial, firmware)).await?;
        }
        let mut session =
            PlaudSession::connect(&context, &recorder, account, &signature, operation).await?;
        session.port = self.port;
        account.remember(serial, signature);
        Ok(Box::new(session))
    }
}
