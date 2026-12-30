use std::{sync::Arc, time::Duration};

use futures_lite::future::or;
use recorders_core::{
    Advertisement, Bluetooth, Clock, GattProfile, ManufacturerData, Peripheral, PlatformError,
    WriteKind, async_trait,
};
use recorders_plaud::testing::{COMPANY, wire};

use crate::{
    Board,
    channel::{Phone, to_radio},
};

const MTU: u16 = 517;
/// An attribute value has at most 512 bytes, whatever the MTU is.
const MAX_WRITE: usize = 512;
/// A connection starts with this limit.
const MINIMUM_MTU: u16 = 23;
const PHONE_ADDRESS: [u8; 6] = [0x02, 0, 0, 0, 0, 0x01];

type Result<T> = std::result::Result<T, PlatformError>;

fn failed(reason: impl Into<String>) -> PlatformError {
    PlatformError::Failed {
        reason: reason.into(),
    }
}

impl Board {
    /// Writes an attribute and waits for the answer of the board.
    async fn write_attribute(&self, handle: Option<u16>, value: &[u8]) -> Result<()> {
        let handle = handle.ok_or_else(|| failed("no such characteristic"))?;
        self.channel().with(|reported| reported.written = None);
        self.channel()
            .send_radio(to_radio::WRITE, &[&handle.to_le_bytes(), value])
            .map_err(|_| PlatformError::Disconnected)?;
        let written = self.channel().wait(|reported| {
            if reported.phone == Phone::Connected {
                reported.written.map(Some)
            } else {
                Some(None)
            }
        });
        match written.await.flatten() {
            Some(0) => Ok(()),
            Some(status) => Err(failed(format!("the write failed with status {status:#x}"))),
            None => Err(PlatformError::Disconnected),
        }
    }
}

#[async_trait]
impl Bluetooth for Board {
    async fn scan(&self, _: Vec<String>, duration: Duration) -> Result<Vec<Advertisement>> {
        let clock = self.channel().clock();
        let end = clock.now() + duration;
        let found = self.channel().wait(|reported| {
            let (_, data) = reported.advertisement()?;
            Some(Advertisement {
                peripheral: "note-pro".into(),
                name: None,
                manufacturer_data: vec![ManufacturerData {
                    company: COMPANY,
                    data: data.to_vec(),
                }],
                rssi: None,
            })
        });
        let over = async {
            clock.sleep_until(end).await;
            None
        };
        Ok(or(found, over).await.into_iter().collect())
    }

    fn peripheral(&self, _: String) -> Result<Arc<dyn Peripheral>> {
        Ok(Arc::new(self.clone()))
    }
}

#[async_trait]
impl Peripheral for Board {
    /// Like a phone, it waits until the recorder advertises.
    async fn connect(&self, profile: GattProfile) -> Result<()> {
        if [&*profile.service, &*profile.notify, &*profile.write]
            != [wire::SERVICE, wire::NOTIFY, wire::WRITE]
        {
            return Err(failed("no such service"));
        }
        let gone = |_| PlatformError::Disconnected;
        let set = self.channel().wait(|reported| {
            let (set, _) = reported.advertisement()?;
            (reported.phone == Phone::Absent).then(|| {
                reported.phone = Phone::Requested;
                reported.notifications.clear();
                set
            })
        });
        let set = set.await.ok_or(PlatformError::Disconnected)?;
        let request = [&[set][..], &MINIMUM_MTU.to_le_bytes(), &PHONE_ADDRESS];
        self.channel()
            .send_radio(to_radio::CONNECT, &request)
            .map_err(gone)?;
        self.channel()
            .wait(|reported| (reported.phone != Phone::Requested).then_some(()))
            .await;
        self.channel()
            .send_radio(to_radio::MTU, &[&MTU.to_le_bytes()])
            .map_err(gone)?;
        let handle = self
            .channel()
            .with(|reported| reported.configuration_handle());
        self.write_attribute(handle, &[1, 0]).await
    }

    async fn disconnect(&self) -> Result<()> {
        let is_open = self.channel().with(|reported| {
            let is_open = matches!(reported.phone, Phone::Requested | Phone::Connected);
            if is_open {
                reported.phone = Phone::Leaving;
            }
            is_open
        });
        if is_open {
            // A failure means that the board stopped, which also ends the connection.
            let _ = self.channel().send_radio(to_radio::DISCONNECT, &[]);
        }
        Ok(())
    }

    async fn max_write(&self, _: WriteKind) -> Result<u32> {
        Ok(MAX_WRITE as u32)
    }

    async fn write(&self, data: Vec<u8>, kind: WriteKind) -> Result<()> {
        if data.len() > MAX_WRITE || kind != WriteKind::WithResponse {
            return Err(failed("the board does not take this write"));
        }
        let handle = self.channel().with(|reported| reported.write_handle());
        self.write_attribute(handle, &data).await
    }

    async fn receive(&self) -> Result<Vec<u8>> {
        let next = self.channel().wait(|reported| {
            if let Some(value) = reported.notifications.pop_front() {
                return Some(Some(value));
            }
            (reported.phone != Phone::Connected).then_some(None)
        });
        next.await.flatten().ok_or(PlatformError::Disconnected)
    }

    async fn read(&self, _: String, _: String) -> Result<Vec<u8>> {
        // Its notify characteristic cannot be read, and the driver reads nothing else.
        Err(failed("reading is not permitted"))
    }
}
