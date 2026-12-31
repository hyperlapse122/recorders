use std::{sync::Arc, time::Duration};

use recorders_core::{
    Advertisement, Context, DeviceDriver, DiscoveredRecorder, Driver, Identity, IfUnregistered,
    Operation, RecorderError, Result, Session, async_trait,
};

use crate::{
    MODEL, PlaudAccount,
    advertisement::{Advertised, COMPANY},
    session::{PlaudSession, open_link, refused},
    wire,
};

const ATTEMPTS: u32 = 3;
const PAUSE: Duration = Duration::from_secs(2);

/// Creates the driver for the Plaud Note Pro that belongs to `account`.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn plaud_driver(account: Arc<PlaudAccount>) -> Arc<Driver> {
    Driver::new(PlaudDriver(account))
}

struct PlaudDriver(Arc<PlaudAccount>);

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
        let account = &self.0;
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
        let mut attempt = 1;
        let mut was_rejected = false;
        let session = loop {
            let link = open_link(&context, &recorder, operation).await?;
            let begun =
                PlaudSession::begin(&context, link, serial, account, &signature, operation).await;
            // The recorder is silent both when it rejects the account and when
            // a packet got lost, so a rejection counts from the second time on.
            match begun {
                Ok(session) => break session,
                Err(RecorderError::NoReply | RecorderError::Disconnected { .. })
                    if attempt < ATTEMPTS => {}
                Err(RecorderError::Unauthorized) if attempt < ATTEMPTS && !was_rejected => {
                    was_rejected = true;
                }
                Err(error) => return Err(error),
            }
            attempt += 1;
            context.sleep(operation, PAUSE).await?;
        };
        account.remember(serial, signature);
        Ok(Box::new(session))
    }
}
