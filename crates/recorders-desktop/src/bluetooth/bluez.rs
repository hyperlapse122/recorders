//! Linux. BlueZ scans, and this crate connects by itself.
//!
//! BlueZ reaches a recorder that supports both kinds of Bluetooth over the
//! classic one, where its protocol does not exist. A socket on the ATT channel
//! of LE names the kind of the address, so it stays on LE. It needs no root.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use recorders_core::{
    Advertisement, GattProfile, ManufacturerData, PlatformError, SystemClock, async_trait,
};
use tokio::time::{Interval, timeout};
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Proxy, Variant, fdo::ManagedObjects};

use super::{
    CLOSE, Radio, Scan,
    att::{AttChannel, AttLink},
    peripheral::{Alive, Link},
    signal,
};
use crate::{
    dbus::{Bus, bus_error, property},
    failed, lock,
};

const BLUEZ: &str = "org.bluez";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const POLL: Duration = Duration::from_millis(500);

/// Opens the ATT channel of an LE peripheral. The future may be dropped.
#[async_trait]
pub(crate) trait Connect: Send + Sync + 'static {
    async fn connect(
        &self,
        local: [u8; 6],
        peer: [u8; 6],
        random: bool,
    ) -> Result<Arc<dyn AttChannel>, PlatformError>;
}

pub(crate) struct Bluez<B, C> {
    bus: B,
    channels: C,
    scanning: Mutex<Option<(Connection, OwnedObjectPath)>>,
}

impl<B: Bus, C: Connect> Bluez<B, C> {
    pub(crate) fn new(bus: B, channels: C) -> Self {
        Self {
            bus,
            channels,
            scanning: Mutex::default(),
        }
    }

    async fn objects(&self) -> Result<(Connection, ManagedObjects), PlatformError> {
        let bus = self.bus.connect().await.map_err(bus_error)?;
        let objects = objects(&bus).await?;
        Ok((bus, objects))
    }
}

async fn proxy<'a>(
    bus: &Connection,
    path: &'a str,
    interface: &'a str,
) -> Result<Proxy<'a>, PlatformError> {
    zbus::proxy::Builder::<Proxy<'_>>::new(bus)
        .destination(BLUEZ)
        .path(path)
        .interface(interface)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map_err(bus_error)
}

async fn objects(bus: &Connection) -> Result<ManagedObjects, PlatformError> {
    proxy(bus, "/", "org.freedesktop.DBus.ObjectManager")
        .await?
        .call("GetManagedObjects", &())
        .await
        .map_err(bus_error)
}

fn adapter(objects: &ManagedObjects) -> Result<OwnedObjectPath, PlatformError> {
    objects
        .iter()
        .filter(|(_, interfaces)| {
            interfaces
                .get(ADAPTER)
                .is_some_and(|adapter| property(adapter, "Powered") == Some(true))
        })
        .map(|(path, _)| path.clone())
        .min_by(|a, b| a.as_str().cmp(b.as_str()))
        .ok_or_else(|| failed("this computer has no Bluetooth adapter that is on"))
}

/// The devices of one adapter, with their addresses.
fn devices<'a>(
    objects: &'a ManagedObjects,
    adapter: &'a OwnedObjectPath,
) -> impl Iterator<
    Item = (
        &'a OwnedObjectPath,
        String,
        &'a HashMap<String, OwnedVariant>,
    ),
> {
    objects.iter().filter_map(|(path, interfaces)| {
        let device = interfaces.get(DEVICE)?;
        let owner: String = property::<zbus::ObjectPath<'static>>(device, "Adapter")?.to_string();
        (owner == adapter.as_str()).then_some((path, property(device, "Address")?, device))
    })
}

#[async_trait]
impl<B: Bus, C: Connect> Radio for Bluez<B, C> {
    async fn ready(&self) -> Result<(), PlatformError> {
        let (_, objects) = self.objects().await?;
        adapter(&objects).map(drop)
    }

    async fn start_scan(&self) -> Result<Box<dyn Scan>, PlatformError> {
        let (bus, objects) = self.objects().await?;
        let adapter = adapter(&objects)?;
        let proxy = proxy(&bus, adapter.as_str(), ADAPTER).await?;
        let filter = HashMap::from([
            ("Transport", Variant::new("le")),
            ("DuplicateData", Variant::new(true)),
        ]);
        proxy
            .call::<_, _, ()>("SetDiscoveryFilter", &(filter,))
            .await
            .map_err(bus_error)?;
        *lock(&self.scanning) = Some((bus.clone(), adapter.clone()));
        proxy
            .call::<_, _, ()>("StartDiscovery", &())
            .await
            .map_err(bus_error)?;
        Ok(Box::new(Hearing {
            bus: bus.clone(),
            adapter: adapter.clone(),
            poll: tokio::time::interval(POLL),
        }))
    }

    async fn stop_scan(&self) -> Result<(), PlatformError> {
        let scanning = lock(&self.scanning).take();
        let Some((bus, adapter)) = scanning else {
            return Ok(());
        };
        let stopped = proxy(&bus, adapter.as_str(), ADAPTER)
            .await?
            .call::<_, _, ()>("StopDiscovery", &())
            .await
            .map_err(bus_error);
        // This also ends a discovery that did not stop.
        let closed = bus.close().await.map_err(bus_error);
        stopped.and(closed)
    }

    async fn is_known(&self, peripheral: &str) -> bool {
        // BlueZ forgets an unpaired device soon after its link ended.
        let Ok((_, objects)) = self.objects().await else {
            return false;
        };
        adapter(&objects).is_ok_and(|adapter| {
            devices(&objects, &adapter).any(|(_, address, _)| address == peripheral)
        })
    }

    async fn open(
        &self,
        peripheral: &str,
        profile: &GattProfile,
        alive: Alive,
    ) -> Result<Arc<dyn Link>, PlatformError> {
        let (local, peer, random) = {
            let (_, objects) = self.objects().await?;
            let adapter = adapter(&objects)?;
            let (_, address, device) = devices(&objects, &adapter)
                .find(|(_, address, _)| address == peripheral)
                .ok_or_else(|| failed("the recorder is not in range"))?;
            let random = property::<String>(device, "AddressType").as_deref() == Some("random");
            let local = objects
                .get(&adapter)
                .and_then(|interfaces| property::<String>(interfaces.get(ADAPTER)?, "Address"));
            // An unknown local address lets the kernel choose the adapter.
            let local = local.as_deref().and_then(octets).unwrap_or_default();
            let peer =
                octets(&address).ok_or_else(|| failed("BlueZ returned a malformed address"))?;
            (local, peer, random)
        };
        let channel = self.channels.connect(local, peer, random).await?;
        AttLink::open(channel, profile, Arc::new(SystemClock::default()), alive).await
    }

    async fn close(&self, peripheral: &str) {
        // BlueZ attaches to the link that the socket opened, and keeps it after
        // the socket closed.
        let release = async {
            let (bus, objects) = self.objects().await?;
            let adapter = adapter(&objects)?;
            for (path, address, _) in devices(&objects, &adapter) {
                if address == peripheral {
                    let device = proxy(&bus, path.as_str(), DEVICE).await?;
                    let _ = device.call::<_, _, ()>("Disconnect", &()).await;
                }
            }
            Ok::<_, PlatformError>(())
        };
        let _ = timeout(CLOSE, release).await;
    }
}

struct Hearing {
    bus: Connection,
    adapter: OwnedObjectPath,
    poll: Interval,
}

#[async_trait]
impl Scan for Hearing {
    async fn next(&mut self) -> Result<Vec<Advertisement>, PlatformError> {
        self.poll.tick().await;
        let objects = objects(&self.bus).await?;
        let on = objects
            .get(&self.adapter)
            .and_then(|interfaces| property(interfaces.get(ADAPTER)?, "Powered"));
        if on != Some(true) {
            return Err(failed("Bluetooth was turned off"));
        }
        // BlueZ lists every device that it remembers, but only one that this scan
        // heard has a signal strength. It clears them when the scan stops.
        Ok(devices(&objects, &self.adapter)
            .filter_map(|(_, peripheral, device)| {
                let rssi = signal(property(device, "RSSI")?)?;
                Some(Advertisement {
                    peripheral,
                    name: property(device, "Name"),
                    manufacturer_data: manufacturer_data(device),
                    rssi: Some(rssi),
                })
            })
            .collect())
    }
}

fn manufacturer_data(device: &HashMap<String, OwnedVariant>) -> Vec<ManufacturerData> {
    let sections: HashMap<u16, OwnedVariant> = device
        .get("ManufacturerData")
        .and_then(|value| value.clone().try_into().ok())
        .unwrap_or_default();
    let mut sections: Vec<_> = sections
        .into_iter()
        .filter_map(|(company, data)| {
            let data = data.try_into().ok()?;
            Some(ManufacturerData { company, data })
        })
        .collect();
    sections.sort_by_key(|section| section.company);
    sections
}

fn octets(address: &str) -> Option<[u8; 6]> {
    let mut parts = address.split(':');
    let mut octets = [0; 6];
    for octet in &mut octets {
        *octet = u8::from_str_radix(parts.next()?, 16).ok()?;
    }
    parts.next().is_none().then_some(octets)
}

#[cfg(test)]
mod tests;
