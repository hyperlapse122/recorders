//! Linux, through NetworkManager.

use std::{
    collections::HashMap,
    ffi::CStr,
    time::{Duration, Instant},
};

use recorders_core::PlatformError;
use serde::{Serialize, de::DeserializeOwned};
use zbus::{Connection, ObjectPath, OwnedObjectPath, OwnedVariant, Proxy, Type, Variant};

use super::switcher::{Adapter, Prior, Recovery, System, check, wait_until};
use crate::{
    dbus::{Bus, bus_error, missing},
    failed,
};

const NM: &str = "org.freedesktop.NetworkManager";
const ROOT: &str = "/org/freedesktop/NetworkManager";
const SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const SETTINGS: &str = "org.freedesktop.NetworkManager.Settings";
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const ACCESS_POINT: &str = "org.freedesktop.NetworkManager.AccessPoint";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const PROFILE: &str = "org.freedesktop.NetworkManager.Settings.Connection";

const WAIT: Duration = Duration::from_secs(20);
const SCAN_AGAIN: Duration = Duration::from_secs(4);

const DEVICE_TYPE_WIFI: u32 = 2;
const DEVICE_DISCONNECTED: u32 = 30;
const DEVICE_ACTIVATED: u32 = 100;
const ACTIVATING: u32 = 1;
const ACTIVATED: u32 = 2;

#[derive(Default)]
pub(crate) struct NetworkManager<B> {
    bus: B,
    /// NetworkManager ends the activation when this connection closes, also
    /// after a crash.
    held: Option<Client>,
    /// Whether the adapter was on another network, or on its way to one, before
    /// the last release.
    moved: bool,
}

/// A blocking view of the bus, for the thread that switches networks.
struct Client(Connection);

impl Client {
    fn run<T>(
        &self,
        path: &str,
        interface: &str,
        request: impl AsyncFnOnce(Proxy<'_>) -> zbus::Result<T>,
    ) -> zbus::Result<T> {
        zbus::block_on(async {
            let proxy = zbus::proxy::Builder::<Proxy<'_>>::new(&self.0)
                .destination(NM)
                .path(path)
                .interface(interface)
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await?;
            request(proxy).await
        })
    }

    fn call<R: DeserializeOwned + Type>(
        &self,
        path: &str,
        interface: &str,
        method: &str,
        body: &(impl Serialize + Type),
    ) -> zbus::Result<R> {
        self.run(path, interface, async |proxy| {
            proxy.call(method, body).await
        })
    }

    fn get<T: DeserializeOwned + Type>(
        &self,
        path: &str,
        interface: &str,
        name: &str,
    ) -> zbus::Result<T> {
        self.run(path, interface, async |proxy| {
            proxy.get_property(name).await
        })
    }

    fn device(&self, adapter: &str) -> Result<OwnedObjectPath, PlatformError> {
        self.call(ROOT, NM, "GetDeviceByIpIface", &(adapter,))
            .map_err(bus_error)
    }

    /// The connection that the device has or is about to have, and the UUID of
    /// its profile.
    fn current(&self, device: &str) -> zbus::Result<Option<(OwnedObjectPath, String)>> {
        let active: OwnedObjectPath = self.get(device, DEVICE, "ActiveConnection")?;
        if active.as_str() == "/" {
            return Ok(None);
        }
        let uuid = self.get(active.as_str(), ACTIVE, "Uuid")?;
        Ok(Some((active, uuid)))
    }

    fn profile(&self, uuid: &str) -> Result<Option<OwnedObjectPath>, PlatformError> {
        match self.call(SETTINGS_PATH, SETTINGS, "GetConnectionByUuid", &(uuid,)) {
            Ok(path) => Ok(Some(path)),
            Err(error) if missing(&error) => Ok(None),
            Err(error) => Err(bus_error(error)),
        }
    }

    /// Whether the adapter has a connection other than the recorder's in one of
    /// these states. NetworkManager lists a new one before the old one is gone.
    fn on_other_network(&self, record: &Recovery, states: &[u32]) -> Result<bool, PlatformError> {
        let device = self.device(&record.adapter)?;
        let recorder = record.profile.to_string();
        let active: Vec<OwnedObjectPath> =
            self.get(ROOT, NM, "ActiveConnections").map_err(bus_error)?;
        Ok(active.iter().any(|path| {
            // A connection can end while this loop runs.
            let matches = || -> zbus::Result<bool> {
                let devices: Vec<OwnedObjectPath> = self.get(path.as_str(), ACTIVE, "Devices")?;
                Ok(devices.contains(&device)
                    && states.contains(&self.get(path.as_str(), ACTIVE, "State")?)
                    && self.get::<String>(path.as_str(), ACTIVE, "Uuid")? != recorder)
            };
            matches().unwrap_or(false)
        }))
    }

    fn access_point(
        &self,
        device: &str,
        ssid: &[u8],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<OwnedObjectPath, PlatformError> {
        let mut requested: Option<Instant> = None;
        let mut found = None;
        wait_until(WAIT, cancelled, || {
            if requested.is_none_or(|time| time.elapsed() >= SCAN_AGAIN) {
                requested = Some(Instant::now());
                let options = HashMap::from([("ssids", Variant::new(vec![ssid.to_vec()]))]);
                // A scan that already runs serves the same purpose.
                let _ = self.call::<()>(device, WIRELESS, "RequestScan", &(options,));
            }
            let points: Vec<OwnedObjectPath> = self
                .call(device, WIRELESS, "GetAllAccessPoints", &())
                .map_err(bus_error)?;
            found = points.into_iter().find(|point| {
                self.get::<Vec<u8>>(point.as_str(), ACCESS_POINT, "Ssid")
                    .is_ok_and(|name| name == ssid)
            });
            Ok(found.is_some())
        })?;
        found.ok_or_else(|| failed("the recorder's network is not in range"))
    }

    fn wait_active(
        &self,
        active: &OwnedObjectPath,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), PlatformError> {
        wait_until(WAIT, cancelled, || {
            match self
                .get(active.as_str(), ACTIVE, "State")
                .map_err(bus_error)?
            {
                ACTIVATED => Ok(true),
                0 | ACTIVATING => Ok(false),
                _ => Err(failed("NetworkManager could not connect to the network")),
            }
        })
    }
}

impl<B: Bus> NetworkManager<B> {
    fn client(&self) -> Result<Client, PlatformError> {
        zbus::block_on(self.bus.connect())
            .map(Client)
            .map_err(bus_error)
    }
}

impl<B: Bus> System for NetworkManager<B> {
    fn adapters(&mut self) -> Result<Vec<Adapter>, PlatformError> {
        let client = self.client()?;
        let devices: Vec<OwnedObjectPath> = client
            .call(ROOT, NM, "GetDevices", &())
            .map_err(bus_error)?;
        let mut adapters = Vec::new();
        for path in devices {
            let path = path.as_str();
            let kind: u32 = client.get(path, DEVICE, "DeviceType").map_err(bus_error)?;
            let state: u32 = client.get(path, DEVICE, "State").map_err(bus_error)?;
            if kind != DEVICE_TYPE_WIFI || state < DEVICE_DISCONNECTED {
                continue;
            }
            adapters.push(Adapter {
                id: client.get(path, DEVICE, "Interface").map_err(bus_error)?,
                prior: match client.current(path) {
                    Ok(None) if state == DEVICE_DISCONNECTED => Prior::Disconnected,
                    Ok(Some((_, uuid))) if state == DEVICE_ACTIVATED => {
                        Prior::Connected(uuid.into_bytes())
                    }
                    _ => Prior::Unknown,
                },
            });
        }
        Ok(adapters)
    }

    fn join(
        &mut self,
        record: &Recovery,
        password: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), PlatformError> {
        let client = self.client()?;
        let device = client.device(&record.adapter)?;
        let access = client.access_point(device.as_str(), record.ssid.as_bytes(), cancelled)?;
        let uuid = record.profile.to_string();
        let settings = HashMap::from([
            (
                "connection",
                HashMap::from([
                    ("id", Variant::new("recorders")),
                    ("uuid", Variant::new(uuid.as_str())),
                    ("type", Variant::new("802-11-wireless")),
                    ("autoconnect", Variant::new(false)),
                    // Without it, NetworkManager asks for the right to add a
                    // profile for every user.
                    (
                        "permissions",
                        Variant::new(vec![format!("user:{}:", user_name()?)]),
                    ),
                ]),
            ),
            (
                "802-11-wireless",
                HashMap::from([("ssid", Variant::new(record.ssid.as_bytes().to_vec()))]),
            ),
            (
                "802-11-wireless-security",
                HashMap::from([
                    ("key-mgmt", Variant::new("wpa-psk")),
                    ("psk", Variant::new(password)),
                ]),
            ),
            // The recorder's network has no internet, so another adapter keeps it.
            (
                "ipv4",
                HashMap::from([
                    ("method", Variant::new("auto")),
                    ("never-default", Variant::new(true)),
                    ("ignore-auto-dns", Variant::new(true)),
                ]),
            ),
            (
                "ipv6",
                HashMap::from([("method", Variant::new("disabled"))]),
            ),
        ]);
        let options = HashMap::from([
            ("persist", Variant::new("volatile")),
            ("bind-activation", Variant::new("dbus-client")),
        ]);
        check(cancelled)?;
        let (_, active, _): (
            OwnedObjectPath,
            OwnedObjectPath,
            HashMap<String, OwnedVariant>,
        ) = client
            .call(
                ROOT,
                NM,
                "AddAndActivateConnection2",
                &(settings, &device, access, options),
            )
            .map_err(bus_error)?;
        self.held.insert(client).wait_active(&active, cancelled)
    }

    fn release(&mut self, record: &Recovery) -> Result<(), PlatformError> {
        let client = self.client();
        // After the release NetworkManager can start to connect to any saved network by itself.
        // Before it, a connection in progress is one that the user asked for.
        self.moved = client.as_ref().is_ok_and(|client| {
            client
                .on_other_network(record, &[ACTIVATING, ACTIVATED])
                .unwrap_or(false)
        });
        // Before the deletion, so that a failed one cannot keep the activation.
        self.held = None;
        let client = client?;
        let Some(profile) = client.profile(&record.profile.to_string())? else {
            return Ok(());
        };
        match client.call::<()>(profile.as_str(), PROFILE, "Delete", &()) {
            Err(error) if !missing(&error) => Err(bus_error(error)),
            _ => Ok(()),
        }
    }

    fn elsewhere(&mut self, record: &Recovery) -> Result<bool, PlatformError> {
        Ok(self.moved || self.client()?.on_other_network(record, &[ACTIVATED])?)
    }

    fn rejoin(&mut self, record: &Recovery, previous: &[u8]) -> Result<(), PlatformError> {
        let previous = std::str::from_utf8(previous).map_err(failed)?;
        let client = self.client()?;
        let device = client.device(&record.adapter)?;
        if let Some((active, uuid)) = client.current(device.as_str()).map_err(bus_error)?
            && uuid == previous
        {
            // NetworkManager can have begun to connect by itself.
            return client.wait_active(&active, &|| false);
        }
        let profile = client
            .profile(previous)?
            .ok_or_else(|| failed("the earlier network is no longer saved"))?;
        let any = ObjectPath::try_from("/").map_err(failed)?;
        let active: OwnedObjectPath = client
            .call(ROOT, NM, "ActivateConnection", &(profile, &device, any))
            .map_err(bus_error)?;
        client.wait_active(&active, &|| false)
    }
}

#[allow(unsafe_code, reason = "std has no user names")]
fn user_name() -> Result<String, PlatformError> {
    let mut storage = vec![0; 16384];
    let mut user = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut result = std::ptr::null_mut();
    // SAFETY: all pointers stay valid for the call, and the length is that of `storage`.
    let status = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            user.as_mut_ptr(),
            storage.as_mut_ptr(),
            storage.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() {
        return Err(failed("this user has no name"));
    }
    // SAFETY: the call succeeded, so `user` is initialized and `pw_name` points to
    // a string that ends with NUL inside `storage`.
    let name = unsafe { CStr::from_ptr(user.assume_init().pw_name) };
    name.to_str().map(str::to_owned).map_err(failed)
}

#[cfg(test)]
mod tests;
