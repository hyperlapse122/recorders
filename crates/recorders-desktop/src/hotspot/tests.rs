use std::{
    fs,
    net::Ipv4Addr,
    path::Path,
    process::Command as Process,
    sync::{Mutex, mpsc::Sender},
    time::{Duration, Instant},
};

use futures_lite::future::{block_on, or, poll_once};
use recorders_core::{Clock, SystemClock};

use super::{
    switcher::{Adapter, Prior, RECORD, Recovery, wait_until},
    *,
};
use crate::lock;

const SSID: &str = "Synthetic Recorder";
const PASSWORD: &str = "test-only-password";
const OLD: &[u8] = b"oldprofile";
const CRASH: &str = "RECORDERS_DESKTOP_SYNTHETIC_CRASH";

/// A Wi-Fi service that follows orders and keeps count.
#[derive(Default)]
struct Fake {
    idle_adapter: bool,
    redacted: bool,
    release_failed: bool,
    rejoin_failed: bool,
    join_failed: bool,
    /// The recorder's network never appears.
    never_found: bool,
    cancel_after_join: Option<Arc<AtomicBool>>,
    active: Option<String>,
    selected: Option<String>,
    rejoined: usize,
    /// The addresses before the join, and after it.
    addresses: Option<[Vec<Ipv4Addr>; 2]>,
    /// Runs in the middle of a join.
    during_join: Option<Box<dyn FnMut() + Send>>,
}

impl System for Fake {
    fn adapters(&mut self) -> Result<Vec<Adapter>, PlatformError> {
        let mut adapters = vec![Adapter {
            id: "current".into(),
            prior: if self.redacted {
                Prior::Unknown
            } else {
                Prior::Connected(OLD.into())
            },
        }];
        if self.idle_adapter {
            adapters.push(Adapter {
                id: "spare".into(),
                prior: Prior::Disconnected,
            });
        }
        Ok(adapters)
    }

    fn join(
        &mut self,
        record: &Recovery,
        _: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), PlatformError> {
        self.selected = Some(record.adapter.clone());
        self.active = Some(record.ssid.clone());
        if let Some(during_join) = &mut self.during_join {
            during_join();
        }
        if self.never_found {
            return wait_until(Duration::from_secs(600), cancelled, || Ok(false));
        }
        if let Some(cancelled) = &self.cancel_after_join {
            cancelled.store(true, Relaxed);
        }
        if self.join_failed {
            return Err(failed("join"));
        }
        Ok(())
    }

    fn addresses(&mut self, _: &str) -> Option<Vec<Ipv4Addr>> {
        let joined = self.active.as_deref() == Some(SSID);
        self.addresses
            .as_ref()
            .map(|addresses| addresses[usize::from(joined)].clone())
    }

    fn release(&mut self, record: &Recovery) -> Result<(), PlatformError> {
        if self.active.as_ref() == Some(&record.ssid) {
            self.active = None;
        }
        if self.release_failed {
            return Err(failed("release"));
        }
        Ok(())
    }

    fn elsewhere(&mut self, record: &Recovery) -> Result<bool, PlatformError> {
        Ok(self
            .active
            .as_ref()
            .is_some_and(|active| *active != record.ssid))
    }

    fn rejoin(&mut self, _: &Recovery, previous: &[u8]) -> Result<(), PlatformError> {
        assert_eq!(previous, OLD);
        self.rejoined += 1;
        if self.rejoin_failed {
            return Err(failed("rejoin"));
        }
        self.active = Some(String::from_utf8(previous.to_vec()).unwrap());
        Ok(())
    }
}

fn switcher(directory: &Path, system: Fake) -> Switcher<Fake> {
    Switcher::new(Some(directory.into()), system)
}

fn join(switcher: &mut Switcher<Fake>) -> Result<(), PlatformError> {
    switcher.join(SSID.into(), PASSWORD, &|| false)
}

fn folder() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[test]
fn prefers_an_idle_adapter_and_leaves_once() {
    let dir = folder();
    let system = Fake {
        idle_adapter: true,
        ..Default::default()
    };
    let mut switcher = switcher(dir.path(), system);
    join(&mut switcher).unwrap();
    assert_eq!(switcher.system.selected.as_deref(), Some("spare"));
    switcher.leave().unwrap();
    switcher.leave().unwrap();
    assert_eq!(switcher.system.rejoined, 0);
    assert!(switcher.system.active.is_none());
    assert!(!dir.path().join(RECORD).exists());
}

#[test]
fn records_the_way_back_without_the_password_and_excludes_other_processes() {
    let dir = folder();
    let record = dir.path().join(RECORD);
    let system = Fake {
        // A crash in the middle of the join needs the record already.
        during_join: Some(Box::new({
            let record = record.clone();
            move || assert!(record.exists())
        })),
        ..Default::default()
    };
    let mut first = switcher(dir.path(), system);
    join(&mut first).unwrap();
    let text = fs::read_to_string(&record).unwrap();
    assert!(text.contains(SSID));
    assert!(!text.contains(PASSWORD));

    let mut second = switcher(dir.path(), Fake::default());
    join(&mut second).unwrap_err();
    second.recover().unwrap_err();
    second.leave().unwrap();
    assert_eq!(first.system.active.as_deref(), Some(SSID));

    first.leave().unwrap();
    assert_eq!(first.system.active.as_deref(), Some("oldprofile"));
    second.recover().unwrap();
    assert_eq!(second.system.rejoined, 0);
}

#[test]
fn a_copy_of_the_lock_in_a_child_process_does_not_block_the_next_join() {
    let dir = folder();
    let mut switcher = switcher(dir.path(), Fake::default());
    join(&mut switcher).unwrap();
    // A child has such a copy between `fork` and `exec`.
    let _copy = switcher.copy_lock().unwrap();
    switcher.leave().unwrap();
    join(&mut switcher).unwrap();
}

#[test]
fn does_not_take_over_a_network_whose_name_is_hidden() {
    let dir = folder();
    let system = Fake {
        redacted: true,
        ..Default::default()
    };
    let mut switcher = switcher(dir.path(), system);
    let refused = join(&mut switcher);
    assert!(matches!(
        refused,
        Err(PlatformError::PermissionDenied { .. })
    ));
    assert!(switcher.system.selected.is_none());
    assert!(!dir.path().join(RECORD).exists());
}

#[test]
fn refuses_access_that_no_network_can_have() {
    let dir = folder();
    let mut switcher = switcher(dir.path(), Fake::default());
    let long = "s".repeat(33);
    let not_hexadecimal = "g".repeat(64);
    for (ssid, password) in [
        ("", PASSWORD),
        (long.as_str(), PASSWORD),
        ("a\0b", PASSWORD),
        (SSID, "short"),
        (SSID, "tab\tinside"),
        (SSID, not_hexadecimal.as_str()),
    ] {
        switcher.join(ssid.into(), password, &|| false).unwrap_err();
    }
    assert!(switcher.system.selected.is_none());
    let hexadecimal = "a".repeat(64);
    switcher.join(SSID.into(), &hexadecimal, &|| false).unwrap();
}

#[test]
fn a_failed_or_cancelled_join_returns_to_the_earlier_network() {
    let cancelled = Arc::new(AtomicBool::new(false));
    let fail = Fake {
        join_failed: true,
        ..Default::default()
    };
    let cancel = Fake {
        cancel_after_join: Some(cancelled.clone()),
        ..Default::default()
    };
    for system in [fail, cancel] {
        let dir = folder();
        let mut switcher = switcher(dir.path(), system);
        switcher
            .join(SSID.into(), PASSWORD, &|| cancelled.load(Relaxed))
            .unwrap_err();
        assert_eq!(switcher.system.active.as_deref(), Some("oldprofile"));
        assert!(!dir.path().join(RECORD).exists());
        assert!(!switcher.is_joined());
    }
}

#[test]
fn waits_for_an_address_of_the_new_network() {
    let old = Ipv4Addr::new(192, 168, 0, 2);
    let new = Ipv4Addr::new(192, 168, 1, 100);
    let own = Ipv4Addr::new(169, 254, 1, 1);
    let limit = Duration::from_millis(300);
    // The earlier network's address counts only when it stays.
    for (after, joined, waited) in [
        (vec![new], true, Duration::ZERO),
        (vec![old], true, limit / 2),
        (vec![own], false, limit),
        (vec![], false, limit),
    ] {
        let dir = folder();
        let system = Fake {
            addresses: Some([vec![old], after.clone()]),
            ..Default::default()
        };
        let mut switcher = switcher(dir.path(), system);
        switcher.address_limit = limit;
        switcher.unchanged_limit = limit / 2;
        let start = Instant::now();
        assert_eq!(join(&mut switcher).is_ok(), joined, "{after:?}");
        assert!(start.elapsed() >= waited, "{after:?}");
    }
}

#[test]
fn a_failed_way_back_stays_owed_and_any_process_can_retry() {
    let dir = folder();
    let record = dir.path().join(RECORD);
    let system = Fake {
        release_failed: true,
        ..Default::default()
    };
    let mut first = switcher(dir.path(), system);
    join(&mut first).unwrap();
    assert_eq!(first.leave(), Err(failed("release")));
    // It rejoins although the release reported a failure.
    assert_eq!(first.system.active.as_deref(), Some("oldprofile"));
    assert!(record.exists());

    first.system.active = None;
    first.system.release_failed = false;
    first.system.rejoin_failed = true;
    assert_eq!(first.leave(), Err(failed("rejoin")));
    assert!(record.exists());

    // `desktop_recover_network` works on its own switcher.
    let mut second = switcher(dir.path(), Fake::default());
    second.recover().unwrap();
    assert_eq!(second.system.active.as_deref(), Some("oldprofile"));
    assert!(!record.exists());
    first.leave().unwrap();
    assert_eq!(first.system.rejoined, 2);
}

#[test]
fn keeps_a_network_that_the_user_chose_since() {
    let dir = folder();
    let mut switcher = switcher(dir.path(), Fake::default());
    join(&mut switcher).unwrap();
    switcher.system.active = Some("cafe".into());
    switcher.leave().unwrap();
    assert_eq!(switcher.system.active.as_deref(), Some("cafe"));
    assert!(!dir.path().join(RECORD).exists());
}

#[test]
fn a_damaged_record_is_reported_and_kept() {
    let dir = folder();
    let record = dir.path().join(RECORD);
    fs::write(&record, "{").unwrap();
    let mut switcher = switcher(dir.path(), Fake::default());
    for result in [switcher.recover(), join(&mut switcher)] {
        assert!(
            matches!(result, Err(PlatformError::Failed { reason }) if reason.contains("damaged"))
        );
    }
    assert!(switcher.system.selected.is_none());
    assert_eq!(fs::read_to_string(&record).unwrap(), "{");
}

#[test]
fn recovery_repairs_an_exit_without_destructors() {
    for (found, kept, rejoined) in [(SSID, "oldprofile", 1), ("cafe", "cafe", 0)] {
        let dir = folder();
        let child = Process::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "hotspot::tests::quit_while_joined",
                "--nocapture",
            ])
            .env(CRASH, dir.path())
            .status()
            .unwrap();
        assert_eq!(child.code(), Some(41));
        assert!(dir.path().join(RECORD).is_file());

        let system = Fake {
            active: Some(found.into()),
            ..Default::default()
        };
        let mut next = switcher(dir.path(), system);
        next.recover().unwrap();
        next.recover().unwrap();
        assert_eq!(next.system.active.as_deref(), Some(kept));
        assert_eq!(next.system.rejoined, rejoined);
        assert!(!dir.path().join(RECORD).exists());
    }
}

/// The child process of the test above.
#[test]
fn quit_while_joined() {
    let Some(path) = std::env::var_os(CRASH) else {
        return;
    };
    let mut switcher = switcher(Path::new(&path), Fake::default());
    join(&mut switcher).unwrap();
    std::process::exit(41);
}

/// Polls like the core: from a thread without an async runtime.
fn run<T>(future: impl Future<Output = T>) -> T {
    let clock = SystemClock::default();
    let limit = clock.sleep_until(Duration::from_secs(20));
    block_on(or(future, async {
        limit.await;
        panic!("the test hangs")
    }))
}

fn access() -> Arc<HotspotAccess> {
    Arc::new(HotspotAccess::new(SSID, PASSWORD))
}

#[test]
fn a_dropped_join_is_undone_before_the_leave_answers() {
    let dir = folder();
    let path = dir.path().to_owned();
    let (entered, joining) = mpsc::channel();
    let (go_on, wait) = mpsc::channel::<()>();
    let hotspot = DesktopHotspot::new(move || {
        let system = Fake {
            during_join: Some(Box::new(move || {
                entered.send(()).unwrap();
                let _ = wait.recv();
            })),
            ..Default::default()
        };
        switcher(&path, system)
    });
    run(async {
        let mut join = hotspot.join(access());
        assert_eq!(poll_once(&mut join).await, None);
        joining.recv_timeout(Duration::from_secs(20)).unwrap();
        drop(join);
        let mut leave = hotspot.leave();
        // The system cannot interrupt a join, so the way back waits for it.
        assert_eq!(poll_once(&mut leave).await, None);
        assert!(dir.path().join(RECORD).exists());
        go_on.send(()).unwrap();
        leave.await.unwrap();
    });
    assert!(!dir.path().join(RECORD).exists());
}

#[test]
fn a_dropped_join_stops_looking_for_the_network() {
    let dir = folder();
    let path = dir.path().to_owned();
    let hotspot = DesktopHotspot::new(move || {
        let system = Fake {
            never_found: true,
            ..Default::default()
        };
        switcher(&path, system)
    });
    run(async {
        let mut join = hotspot.join(access());
        assert_eq!(poll_once(&mut join).await, None);
        drop(join);
        hotspot.leave().await.unwrap();
    });
}

#[test]
fn a_dropped_leave_still_happens() {
    let dir = folder();
    let path = dir.path().to_owned();
    let hotspot = DesktopHotspot::new(move || switcher(&path, Fake::default()));
    run(async {
        hotspot.join(access()).await.unwrap();
        let _ = poll_once(hotspot.leave()).await;
        // A join would be refused if the network was still in use.
        hotspot.join(access()).await.unwrap();
        hotspot.leave().await.unwrap();
    });
}

#[test]
fn the_leave_after_a_refused_join_keeps_the_other_recorder_connected() {
    let dir = folder();
    let path = dir.path().to_owned();
    let record = dir.path().join(RECORD);
    let hotspot = DesktopHotspot::new(move || switcher(&path, Fake::default()));
    run(async {
        hotspot.join(access()).await.unwrap();
        hotspot.join(access()).await.unwrap_err();
        hotspot.leave().await.unwrap();
        assert!(record.exists());
        hotspot.leave().await.unwrap();
        assert!(!record.exists());
    });
}

/// Tells when the thread that switches networks has ended.
struct Ended(Mutex<Fake>, Sender<Option<String>>);

impl Drop for Ended {
    fn drop(&mut self) {
        let _ = self.1.send(lock(&self.0).active.clone());
    }
}

impl System for Ended {
    fn adapters(&mut self) -> Result<Vec<Adapter>, PlatformError> {
        lock(&self.0).adapters()
    }

    fn join(
        &mut self,
        record: &Recovery,
        password: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), PlatformError> {
        lock(&self.0).join(record, password, cancelled)
    }

    fn release(&mut self, record: &Recovery) -> Result<(), PlatformError> {
        lock(&self.0).release(record)
    }

    fn elsewhere(&mut self, record: &Recovery) -> Result<bool, PlatformError> {
        lock(&self.0).elsewhere(record)
    }

    fn rejoin(&mut self, record: &Recovery, previous: &[u8]) -> Result<(), PlatformError> {
        lock(&self.0).rejoin(record, previous)
    }
}

#[test]
fn dropping_the_hotspot_returns_to_the_earlier_network() {
    let dir = folder();
    let path = dir.path().to_owned();
    let (sender, ended) = mpsc::channel();
    let hotspot =
        DesktopHotspot::new(move || Switcher::new(Some(path), Ended(Mutex::default(), sender)));
    run(hotspot.join(access())).unwrap();
    drop(hotspot);
    let active = ended.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(active.as_deref(), Some("oldprofile"));
    assert!(!dir.path().join(RECORD).exists());
}
