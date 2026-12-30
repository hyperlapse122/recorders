//! Scans shared by several drivers.

use std::time::Duration;

use recorders_core::{
    Advertisement, CancelToken, Central, Context, DiscoveredRecorder, Driver, Error, GattProfile,
    HotspotAccess, Link, PeripheralId, Recorder, Registration, Result, discover,
};

struct Air(Vec<(&'static str, Option<i16>)>);

impl Central for Air {
    fn scan(&self, _: Duration, cancel: &CancelToken) -> Result<Vec<Advertisement>> {
        cancel.check()?;
        Ok(self
            .0
            .iter()
            .map(|(name, rssi)| Advertisement {
                id: PeripheralId::new(*name),
                name: Some((*name).into()),
                manufacturer_data: vec![],
                rssi: *rssi,
            })
            .collect())
    }

    fn connect(&self, _: &PeripheralId, _: &GattProfile) -> Result<Box<dyn Link>> {
        Err(Error::Disconnected)
    }
}

struct Prefix(&'static str);

impl Driver for Prefix {
    fn identify(&self, advertisement: &Advertisement) -> Option<DiscoveredRecorder> {
        let serial = advertisement.name.as_deref()?.strip_prefix(self.0)?.into();
        Some(DiscoveredRecorder {
            advertisement: advertisement.clone(),
            model: self.0,
            serial,
            registered: None,
        })
    }

    fn connect(
        &self,
        _: &Context,
        _: &DiscoveredRecorder,
        _: Registration,
        _: &CancelToken,
    ) -> Result<Box<dyn Recorder>> {
        Err(Error::Disconnected)
    }
}

#[test]
fn one_scan_serves_every_driver_and_puts_the_nearest_recorder_first() {
    let air = Air(vec![
        ("a-1", Some(-80)),
        ("headphones", Some(-20)),
        ("b-2", Some(-40)),
        ("a-3", None),
    ]);
    let found = discover(
        &air,
        &[&Prefix("a-"), &Prefix("b-")],
        Duration::ZERO,
        &CancelToken::new(),
    )
    .unwrap();
    let found: Vec<_> = found
        .iter()
        .map(|(driver, recorder)| (*driver, recorder.serial.as_str()))
        .collect();
    assert_eq!(found, [(1, "2"), (0, "1"), (0, "3")]);
}

#[test]
fn cancelling_a_clone_stops_the_scan() {
    let cancel = CancelToken::new();
    cancel.clone().cancel();
    let result = discover(&Air(vec![]), &[], Duration::ZERO, &cancel);
    assert!(matches!(result, Err(Error::Cancelled)));
}

#[test]
fn debug_output_hides_the_hotspot_password() {
    let access = HotspotAccess {
        ssid: "Recorder".into(),
        password: "correct-horse".into(),
    };
    assert!(!format!("{access:?}").contains("correct-horse"));
}
