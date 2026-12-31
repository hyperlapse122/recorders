//! macOS, through CoreWLAN.
#![allow(unsafe_code, reason = "calls the Objective-C part in core_wlan.m")]

use std::{
    ffi::{CStr, CString, c_char, c_int},
    net::{IpAddr, Ipv4Addr},
    time::Duration,
};

use recorders_core::PlatformError;

use super::switcher::{Adapter, Prior, Recovery, System, check, wait_until};
use crate::failed;

const JOIN_LIMIT: Duration = Duration::from_secs(45);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Interface {
    name: [c_char; 32],
    active: c_int,
    ssid_len: usize,
    ssid: [u8; 32],
}

unsafe extern "C" {
    fn recorders_wlan_interfaces(out: *mut Interface, capacity: usize) -> usize;
    fn recorders_wlan_has_profile(iface: *const c_char, ssid: *const u8, len: usize) -> c_int;
    fn recorders_wlan_join(
        iface: *const c_char,
        ssid: *const u8,
        len: usize,
        password: *const c_char,
    ) -> c_int;
    fn recorders_wlan_leave(
        iface: *const c_char,
        ssid: *const u8,
        len: usize,
        keep_profile: c_int,
    ) -> c_int;
    fn recorders_wlan_request_location() -> c_int;
}

pub(crate) fn request_location() -> Result<(), PlatformError> {
    // SAFETY: the call takes no arguments.
    match unsafe { recorders_wlan_request_location() } {
        -2 => Err(PlatformError::PermissionDenied {
            reason: "the user did not allow this application to use the location".into(),
        }),
        code => status(code),
    }
}

#[derive(Default)]
pub(crate) struct CoreWlan;

impl System for CoreWlan {
    fn adapters(&mut self) -> Result<Vec<Adapter>, PlatformError> {
        let mut interfaces = [Interface::default(); 16];
        // SAFETY: the function writes at most `capacity` entries, and ends each name with NUL.
        let count = unsafe { recorders_wlan_interfaces(interfaces.as_mut_ptr(), interfaces.len()) };
        interfaces[..count]
            .iter()
            .map(|interface| {
                // SAFETY: the name ends with NUL.
                let id = unsafe { CStr::from_ptr(interface.name.as_ptr()) };
                let ssid = &interface.ssid[..interface.ssid_len];
                Ok(Adapter {
                    id: id.to_str().map_err(failed)?.into(),
                    prior: if !ssid.is_empty() {
                        Prior::Connected(ssid.to_vec())
                    } else if interface.active != 0 {
                        Prior::Unknown
                    } else {
                        Prior::Disconnected
                    },
                })
            })
            .collect()
    }

    fn has_profile(&mut self, adapter: &str, ssid: &str) -> Result<bool, PlatformError> {
        let adapter = CString::new(adapter).map_err(failed)?;
        // SAFETY: both pointers stay valid for this synchronous call.
        let code =
            unsafe { recorders_wlan_has_profile(adapter.as_ptr(), ssid.as_ptr(), ssid.len()) };
        match code {
            1 => Ok(true),
            code => status(code).map(|()| false),
        }
    }

    fn join(
        &mut self,
        record: &Recovery,
        password: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), PlatformError> {
        let adapter = CString::new(record.adapter.as_str()).map_err(failed)?;
        let password = CString::new(password).map_err(failed)?;
        let ssid = record.ssid.as_bytes();
        // The recorder's network starts seconds after the request, so one scan can miss it.
        wait_until(JOIN_LIMIT, cancelled, || {
            // CoreWLAN cannot interrupt an association. It settles before any release.
            // SAFETY: the pointers stay valid for this synchronous call.
            let code = unsafe {
                recorders_wlan_join(
                    adapter.as_ptr(),
                    ssid.as_ptr(),
                    ssid.len(),
                    password.as_ptr(),
                )
            };
            match code {
                1 => Ok(false),
                code => status(code).map(|()| true),
            }
        })?;
        check(cancelled)
    }

    fn addresses(&mut self, adapter: &str) -> Option<Vec<Ipv4Addr>> {
        let interfaces = if_addrs::get_if_addrs().unwrap_or_default();
        Some(
            interfaces
                .into_iter()
                .filter(|interface| interface.name == adapter)
                .filter_map(|interface| match interface.ip() {
                    IpAddr::V4(address) => Some(address),
                    IpAddr::V6(_) => None,
                })
                .collect(),
        )
    }

    fn release(&mut self, record: &Recovery) -> Result<(), PlatformError> {
        let adapter = CString::new(record.adapter.as_str()).map_err(failed)?;
        let ssid = record.ssid.as_bytes();
        // It leaves only the recorder's network, not one that the user chose since.
        // SAFETY: the pointers stay valid for this synchronous call.
        status(unsafe {
            recorders_wlan_leave(
                adapter.as_ptr(),
                ssid.as_ptr(),
                ssid.len(),
                record.preexisting_profile.into(),
            )
        })
    }

    // macOS chooses the next network by itself. Joining the earlier one from here
    // would need its password, and macOS asks the user before it hands that out.
    fn elsewhere(&mut self, _: &Recovery) -> Result<bool, PlatformError> {
        Ok(true)
    }

    fn rejoin(&mut self, _: &Recovery, _: &[u8]) -> Result<(), PlatformError> {
        Ok(())
    }
}

fn status(code: c_int) -> Result<(), PlatformError> {
    match code {
        0 => Ok(()),
        -2 | -3 => Err(PlatformError::PermissionDenied {
            reason: "macOS hides the names of Wi-Fi networks. Allow this application to use the \
                     location, and start it with Finder or `open`, not from a terminal"
                .into(),
        }),
        _ => Err(failed("macOS could not switch the Wi-Fi network")),
    }
}
