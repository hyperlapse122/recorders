//! Joining a recorder's network and returning to the earlier one.
//!
//! The systems' calls block, and some of them cannot be interrupted. One thread
//! makes them in order, so a cancelled `join` never leaves half of a change.

mod switcher;

#[cfg(target_os = "macos")]
mod core_wlan;
#[cfg(any(target_os = "linux", all(test, unix)))]
mod network_manager;
#[cfg(target_os = "windows")]
mod wlan_api;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::Relaxed},
    mpsc,
};

use recorders_core::{Hotspot, HotspotAccess, PlatformError, async_trait};
use tokio::sync::oneshot;

use crate::{failed, runtime};
use switcher::{Switcher, System, state_directory};

#[cfg(target_os = "macos")]
type SystemWifi = core_wlan::CoreWlan;
#[cfg(target_os = "linux")]
type SystemWifi = network_manager::NetworkManager<crate::dbus::SystemBus>;
#[cfg(target_os = "windows")]
type SystemWifi = wlan_api::WlanApi;

fn switcher() -> Switcher<SystemWifi> {
    Switcher::new(state_directory(), SystemWifi::default())
}

pub(crate) fn system() -> DesktopHotspot {
    DesktopHotspot::new(switcher)
}

pub(crate) async fn recover() -> Result<(), PlatformError> {
    runtime::finish(async {
        let recovery = tokio::task::spawn_blocking(|| switcher().recover());
        recovery.await.unwrap_or_else(|error| Err(failed(error)))
    })
    .await
}

pub(crate) fn request_location() -> Result<(), PlatformError> {
    #[cfg(target_os = "macos")]
    return core_wlan::request_location();
    #[cfg(not(target_os = "macos"))]
    Ok(())
}

type Answer = oneshot::Sender<Result<(), PlatformError>>;

enum Command {
    Join {
        access: Arc<HotspotAccess>,
        cancelled: Arc<AtomicBool>,
        answer: Answer,
    },
    Leave(Answer),
}

/// Dropping it leaves the network.
pub(crate) struct DesktopHotspot(mpsc::Sender<Command>);

impl DesktopHotspot {
    pub(crate) fn new<S: System>(switcher: impl FnOnce() -> Switcher<S> + Send + 'static) -> Self {
        let (sender, commands) = mpsc::channel();
        std::thread::Builder::new()
            .name("recorders-network".into())
            .spawn(move || serve(switcher(), &commands))
            .expect("the operating system starts threads");
        Self(sender)
    }

    async fn ask(&self, command: impl FnOnce(Answer) -> Command) -> Result<(), PlatformError> {
        let (sender, answer) = oneshot::channel();
        let ended = || failed("the thread that switches networks has ended");
        self.0.send(command(sender)).map_err(|_| ended())?;
        answer.await.unwrap_or_else(|_| Err(ended()))
    }
}

fn serve<S: System>(mut switcher: Switcher<S>, commands: &mpsc::Receiver<Command>) {
    // The core calls `leave` after each `join`, also after a refused one. Such a
    // `leave` must not end the connection of the other recorder.
    let mut refused = 0_usize;
    for command in commands {
        match command {
            Command::Join {
                access,
                cancelled,
                answer,
            } => {
                let joined = if switcher.is_joined() {
                    refused += 1;
                    Err(failed("this computer is on another recorder's network"))
                } else {
                    switcher.join(access.ssid(), &access.password(), &|| {
                        cancelled.load(Relaxed)
                    })
                };
                let _ = answer.send(joined);
            }
            Command::Leave(answer) => {
                let left = if refused > 0 {
                    refused -= 1;
                    Ok(())
                } else {
                    switcher.leave()
                };
                let _ = answer.send(left);
            }
        }
    }
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

#[async_trait]
impl Hotspot for DesktopHotspot {
    async fn join(&self, access: Arc<HotspotAccess>) -> Result<(), PlatformError> {
        let cancel = CancelOnDrop(Arc::default());
        let cancelled = cancel.0.clone();
        self.ask(|answer| Command::Join {
            access,
            cancelled,
            answer,
        })
        .await
    }

    async fn leave(&self) -> Result<(), PlatformError> {
        self.ask(Command::Leave).await
    }
}

#[cfg(test)]
mod tests;
