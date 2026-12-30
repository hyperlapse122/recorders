//! The decisions of a network switch, and the file that records the way back.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::ErrorKind,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use recorders_core::PlatformError;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use uuid::Uuid;

use crate::failed;

pub(crate) const RECORD: &str = "wifi-recovery.json";
const LOCK: &str = "wifi.lock";
const POLL: Duration = Duration::from_millis(200);

pub(crate) struct Adapter {
    pub(crate) id: String,
    pub(crate) prior: Prior,
}

pub(crate) enum Prior {
    Disconnected,
    /// The system's name of the network or of its profile.
    Connected(Vec<u8>),
    /// Connected or connecting, but the system does not say to what.
    Unknown,
}

/// What a later process needs to undo a switch. It never contains the password.
#[derive(Serialize, Deserialize)]
pub(crate) struct Recovery {
    pub(crate) adapter: String,
    pub(crate) ssid: String,
    pub(crate) previous: Option<Vec<u8>>,
    pub(crate) profile: Uuid,
    pub(crate) preexisting_profile: bool,
}

/// The Wi-Fi service of an operating system.
pub(crate) trait System: 'static {
    fn adapters(&mut self) -> Result<Vec<Adapter>, PlatformError>;

    /// Whether the user already saved a network with this name, which a release
    /// must then keep.
    fn has_profile(&mut self, _adapter: &str, _ssid: &str) -> Result<bool, PlatformError> {
        Ok(false)
    }

    fn join(
        &mut self,
        record: &Recovery,
        password: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), PlatformError>;

    /// The IPv4 addresses of the adapter, or `None` when `join` already waits
    /// for one.
    fn addresses(&mut self, _adapter: &str) -> Option<Vec<Ipv4Addr>> {
        None
    }

    fn release(&mut self, record: &Recovery) -> Result<(), PlatformError>;

    /// Whether the adapter is on a network other than the recorder's, or was on
    /// its way to one that the user chose when `release` was called. Always true
    /// where the system picks the network.
    fn elsewhere(&mut self, record: &Recovery) -> Result<bool, PlatformError>;

    fn rejoin(&mut self, record: &Recovery, previous: &[u8]) -> Result<(), PlatformError>;
}

struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        // Closing the file is not enough while a child process of the
        // application, which has not started its program yet, has a copy.
        let _ = self.0.unlock();
    }
}

enum Hold {
    Nothing,
    /// The lock keeps other processes from switching and from recovering.
    Joined(Lock),
    /// The way back failed. The record stays, and the lock is free, so that any
    /// process can retry.
    Owing,
}

pub(crate) struct Switcher<S: System> {
    directory: Option<PathBuf>,
    pub(crate) system: S,
    hold: Hold,
    /// How long to wait for an address on the new network.
    pub(crate) address_limit: Duration,
    /// How long an address must stay the same to count as one of the new
    /// network.
    pub(crate) unchanged_limit: Duration,
}

pub(crate) fn state_directory() -> Option<PathBuf> {
    #[cfg(unix)]
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    #[cfg(target_os = "linux")]
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| home().map(|path| path.join(".local/state")));
    #[cfg(target_os = "macos")]
    let base = home().map(|path| path.join("Library/Application Support"));
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    base.filter(|path| path.is_absolute())
        .map(|path| path.join("recorders"))
}

impl<S: System> Switcher<S> {
    pub(crate) fn new(directory: Option<PathBuf>, system: S) -> Self {
        Self {
            directory,
            system,
            hold: Hold::Nothing,
            address_limit: Duration::from_secs(15),
            unchanged_limit: Duration::from_secs(5),
        }
    }

    pub(crate) fn is_joined(&self) -> bool {
        matches!(self.hold, Hold::Joined(_))
    }

    fn directory(&self) -> Result<&Path, PlatformError> {
        self.directory
            .as_deref()
            .ok_or_else(|| failed("this user has no folder for application data"))
    }

    fn lock(&self) -> Result<Lock, PlatformError> {
        let directory = self.directory()?;
        create_directory(directory)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join(LOCK))
            .map_err(failed)?;
        file.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => busy(),
            TryLockError::Error(error) => failed(error),
        })?;
        Ok(Lock(file))
    }

    /// Follows the record, and removes it only after everything succeeded.
    fn restore(&mut self) -> Result<(), PlatformError> {
        let path = self.directory()?.join(RECORD);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(failed(error)),
        };
        let record: Recovery = serde_json::from_slice(&bytes)
            .map_err(|error| failed(format!("{} is damaged: {error}", path.display())))?;
        let released = self.system.release(&record);
        // Look only after the release, because the user can choose another network until then.
        let rejoined = match &record.previous {
            Some(previous) => match self.system.elsewhere(&record) {
                Ok(true) => Ok(()),
                Ok(false) => self.system.rejoin(&record, previous),
                Err(error) => Err(error),
            },
            None => Ok(()),
        };
        released.and(rejoined)?;
        fs::remove_file(path).map_err(failed)
    }

    /// Follows a record that another switcher left.
    pub(crate) fn recover(&mut self) -> Result<(), PlatformError> {
        if self.is_joined() {
            return Err(busy());
        }
        let _lock = self.lock()?;
        self.restore()?;
        self.hold = Hold::Nothing;
        Ok(())
    }

    pub(crate) fn join(
        &mut self,
        ssid: String,
        password: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), PlatformError> {
        if self.is_joined() {
            return Err(busy());
        }
        validate(&ssid, password)?;
        check(cancelled)?;
        let lock = self.lock()?;
        self.restore()?;
        self.hold = Hold::Nothing;
        check(cancelled)?;
        let adapters = self.system.adapters()?;
        let adapter = adapters
            .iter()
            .find(|adapter| matches!(adapter.prior, Prior::Disconnected))
            .or_else(|| {
                adapters
                    .iter()
                    .find(|adapter| matches!(adapter.prior, Prior::Connected(_)))
            })
            .ok_or_else(|| {
                if adapters.is_empty() {
                    failed("this computer has no Wi-Fi adapter that is on")
                } else {
                    PlatformError::PermissionDenied {
                        reason: "the system does not say which network the Wi-Fi adapter uses, \
                                 so the way back would be lost"
                            .into(),
                    }
                }
            })?;
        let record = Recovery {
            adapter: adapter.id.clone(),
            previous: match &adapter.prior {
                Prior::Connected(previous) => Some(previous.clone()),
                _ => None,
            },
            profile: Uuid::new_v4(),
            preexisting_profile: self.system.has_profile(&adapter.id, &ssid)?,
            ssid,
        };
        let before = self.system.addresses(&record.adapter);
        check(cancelled)?;
        self.write(&record)?;
        self.hold = Hold::Joined(lock);
        let joined = self
            .system
            .join(&record, password, cancelled)
            .and_then(|()| self.wait_for_address(&record, before, cancelled))
            .and_then(|()| check(cancelled));
        if joined.is_err() {
            // The caller learns why the join failed. A failed way back stays
            // owed, and the next `leave` reports it.
            let _ = self.leave();
        }
        joined
    }

    /// macOS and Windows finish a join before the network assigned an address,
    /// and the address of the earlier network can still be there.
    fn wait_for_address(
        &mut self,
        record: &Recovery,
        before: Option<Vec<Ipv4Addr>>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), PlatformError> {
        let Some(before) = before else {
            return Ok(());
        };
        let start = Instant::now();
        let unchanged_limit = self.unchanged_limit;
        wait_until(self.address_limit, cancelled, || {
            let addresses = self.system.addresses(&record.adapter).unwrap_or_default();
            Ok(addresses.iter().any(|address| {
                !address.is_link_local()
                    && (!before.contains(address) || start.elapsed() >= unchanged_limit)
            }))
        })
    }

    fn write(&self, record: &Recovery) -> Result<(), PlatformError> {
        let directory = self.directory()?;
        let file = NamedTempFile::new_in(directory).map_err(failed)?;
        serde_json::to_writer(file.as_file(), record).map_err(failed)?;
        file.as_file().sync_all().map_err(failed)?;
        file.persist_noclobber(directory.join(RECORD))
            .map_err(failed)?;
        #[cfg(unix)]
        File::open(directory)
            .and_then(|directory| directory.sync_all())
            .map_err(failed)?;
        Ok(())
    }

    /// Returns to the earlier network. Succeeds when there is nothing to undo.
    pub(crate) fn leave(&mut self) -> Result<(), PlatformError> {
        let _lock = match std::mem::replace(&mut self.hold, Hold::Owing) {
            Hold::Nothing => {
                self.hold = Hold::Nothing;
                return Ok(());
            }
            Hold::Joined(lock) => lock,
            Hold::Owing => self.lock()?,
        };
        self.restore()?;
        self.hold = Hold::Nothing;
        Ok(())
    }
}

#[cfg(test)]
impl<S: System> Switcher<S> {
    pub(crate) fn copy_lock(&self) -> Option<File> {
        match &self.hold {
            Hold::Joined(lock) => lock.0.try_clone().ok(),
            _ => None,
        }
    }

    /// Ends like a process that crashed.
    #[cfg(unix)]
    pub(crate) fn forget(mut self) {
        self.hold = Hold::Nothing;
    }
}

impl<S: System> Drop for Switcher<S> {
    fn drop(&mut self) {
        let _ = self.leave();
    }
}

fn validate(ssid: &str, password: &str) -> Result<(), PlatformError> {
    if ssid.is_empty() || ssid.len() > 32 || ssid.contains('\0') {
        return Err(failed("the recorder sent an invalid network name"));
    }
    let printable = password.bytes().all(|byte| (32..=126).contains(&byte));
    let hexadecimal = password.bytes().all(|byte| byte.is_ascii_hexdigit());
    match password.len() {
        8..=63 if printable => Ok(()),
        64 if hexadecimal => Ok(()),
        _ => Err(failed("the recorder sent an invalid network password")),
    }
}

fn create_directory(path: &Path) -> Result<(), PlatformError> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(failed)
}

fn busy() -> PlatformError {
    failed("this computer is on a recorder's network")
}

pub(crate) fn check(cancelled: &dyn Fn() -> bool) -> Result<(), PlatformError> {
    if cancelled() {
        return Err(failed("the join was cancelled"));
    }
    Ok(())
}

pub(crate) fn wait_until(
    limit: Duration,
    cancelled: &dyn Fn() -> bool,
    mut ready: impl FnMut() -> Result<bool, PlatformError>,
) -> Result<(), PlatformError> {
    let deadline = Instant::now() + limit;
    loop {
        check(cancelled)?;
        if ready()? {
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(failed("the network did not answer in time"));
        }
        std::thread::sleep(remaining.min(POLL));
    }
}
