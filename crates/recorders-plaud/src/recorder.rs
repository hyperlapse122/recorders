use std::sync::Arc;

use recorders_core::{
    Load, MaintenanceCapabilities, MaintenanceSupport, Operation, Recorder, RecorderError, Result,
};

use crate::{
    PlaudLiveAudio,
    session::{PlaudSession, refused},
    wire,
};

/// The first firmware builds that know the battery modes.
const BATTERY_MODES: u32 = 65_792;
const AUTOMATIC_MODE: u32 = 66_304;

/// How much battery the recorder spends on a recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum PlaudBatteryMode {
    /// The best audio.
    Normal,
    /// The longest battery life.
    LowPower,
    /// The recorder chooses.
    Automatic,
}

/// Whether Apple's Find My can locate the recorder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum PlaudFindMy {
    /// It is off.
    Off,
    /// It waits for a phone to pair.
    WaitsForPairing,
    /// It is paired.
    Paired,
    /// It is paired, but stopped.
    Stopped,
}

/// The settings of a recorder. A setting that its firmware lacks is `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PlaudSettings {
    /// See [`PlaudRecorder::set_battery_mode`].
    pub battery_mode: Option<PlaudBatteryMode>,
    /// See [`PlaudRecorder::set_beacon`].
    pub beacon: Option<bool>,
    /// See [`PlaudRecorder::start_find_my`].
    pub find_my: Option<PlaudFindMy>,
}

/// Reaches what only a Plaud recorder has. Fails with `Unsupported` for a
/// recorder of another driver.
// Not a constructor: UniFFI 0.33 does not rename the error type of one.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn plaud_recorder(recorder: Arc<Recorder>) -> Result<Arc<PlaudRecorder>> {
    if recorder.is::<PlaudSession>() {
        Ok(Arc::new(PlaudRecorder(recorder)))
    } else {
        Err(RecorderError::Unsupported {
            reason: "this is not a Plaud recorder".into(),
        })
    }
}

/// The features that only a Plaud Note Pro has.
#[derive(Debug)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct PlaudRecorder(Arc<Recorder>);

impl PlaudRecorder {
    async fn command<T: Send + 'static>(
        &self,
        run: impl AsyncFnOnce(&mut PlaudSession, &Operation) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.0.run(Load::Command, run).await
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl PlaudRecorder {
    /// Reports the maintenance operations exposed by the Plaud driver.
    pub fn maintenance_capabilities(&self) -> MaintenanceCapabilities {
        use MaintenanceSupport::{RequiresIdle, Unsupported};

        MaintenanceCapabilities {
            unbind_ownership: Unsupported,
            format_storage: Unsupported,
            factory_reset: Unsupported,
            reset_find_my: RequiresIdle,
            grant_access: Unsupported,
            revoke_access: Unsupported,
        }
    }

    /// Changes the name that it shows: 1 to 31 bytes of UTF-8. Fails with
    /// `Busy` while a recording is active.
    pub async fn set_name(&self, name: String) -> Result<()> {
        let name = name.trim().to_owned();
        if name.is_empty() || name.len() > wire::MAX_NAME || name.contains('\0') {
            return Err(RecorderError::InvalidInput {
                reason: "a name has 1 to 31 bytes".into(),
            });
        }
        self.command(async move |session, operation| {
            session.require_idle(operation).await?;
            let payload = wire::set_name(&name);
            let stored = session.ask(operation, &wire::SET_NAME, &payload).await?;
            if stored == name {
                Ok(())
            } else {
                Err(refused("the recorder kept another name"))
            }
        })
        .await
    }

    /// Reads the settings.
    pub async fn settings(&self) -> Result<PlaudSettings> {
        self.command(async |session, operation| {
            let state = session.state(operation).await?;
            let battery_mode = if session.firmware >= BATTERY_MODES {
                match session.setting(operation, wire::BATTERY_MODE).await? {
                    Some(0) => Some(PlaudBatteryMode::Normal),
                    Some(1) => Some(PlaudBatteryMode::LowPower),
                    Some(2) => Some(PlaudBatteryMode::Automatic),
                    _ => None,
                }
            } else {
                None
            };
            let beacon = session.setting(operation, wire::BEACON).await?;
            let find_my = if state.has_find_my {
                match session.setting(operation, wire::FIND_MY).await? {
                    Some(0) => Some(PlaudFindMy::Off),
                    Some(1) => Some(PlaudFindMy::WaitsForPairing),
                    Some(2) => Some(PlaudFindMy::Paired),
                    Some(3) => Some(PlaudFindMy::Stopped),
                    _ => None,
                }
            } else {
                None
            };
            Ok(PlaudSettings {
                battery_mode,
                beacon: beacon.map(|value| value != 0),
                find_my,
            })
        })
        .await
    }

    /// Changes the battery mode. Fails with `Unsupported` when the firmware
    /// lacks it, and with `Busy` while a recording is active.
    pub async fn set_battery_mode(&self, mode: PlaudBatteryMode) -> Result<()> {
        self.command(async move |session, operation| {
            let (value, needed) = match mode {
                PlaudBatteryMode::Normal => (0, BATTERY_MODES),
                PlaudBatteryMode::LowPower => (1, BATTERY_MODES),
                PlaudBatteryMode::Automatic => (2, AUTOMATIC_MODE),
            };
            if session.firmware < needed {
                return Err(RecorderError::Unsupported {
                    reason: format!("this battery mode needs firmware V{needed}"),
                });
            }
            session.require_idle(operation).await?;
            session.change(operation, wire::BATTERY_MODE, value).await
        })
        .await
    }

    /// Turns the beacon that wakes the application on or off.
    pub async fn set_beacon(&self, on: bool) -> Result<()> {
        self.command(async move |session, operation| {
            session.change(operation, wire::BEACON, on.into()).await
        })
        .await
    }

    /// Starts pairing with Find My. Fails with `Busy` while a recording is active.
    pub async fn start_find_my(&self) -> Result<()> {
        self.command(async |session, operation| {
            if !session.require_idle(operation).await?.has_find_my {
                return Err(RecorderError::Unsupported {
                    reason: "this recorder has no Find My".into(),
                });
            }
            session.change(operation, wire::FIND_MY, 1).await
        })
        .await
    }

    /// Removes the Find My pairing. The recorder then restarts, which ends this
    /// connection. Fails with `Busy` while a recording is active.
    pub async fn reset_find_my(&self) -> Result<()> {
        self.command(async |session, operation| {
            session.require_idle(operation).await?;
            session.send(wire::RESET_FIND_MY, &[]).await?;
            // It does not answer.
            session.context.close().await;
            Ok(())
        })
        .await
    }

    /// Turns the USB disk on or off, from the next cable connection on.
    pub async fn set_usb_disk(&self, on: bool) -> Result<()> {
        self.command(async move |session, operation| {
            let payload = [u8::from(!on)];
            if session.ask(operation, &wire::USB_DISK, &payload).await? == on {
                Ok(())
            } else {
                Err(refused("the recorder kept its USB mode"))
            }
        })
        .await
    }

    /// Starts to send the audio of the active recording while it runs.
    ///
    /// Fails with `Refused` when no recording is active, and with `Busy` when
    /// live audio already runs.
    pub async fn live_audio(&self) -> Result<Arc<PlaudLiveAudio>> {
        PlaudLiveAudio::start(self.0.clone()).await.map(Arc::new)
    }

    /// Asks the account service for a newer firmware, and returns its version,
    /// for example `V67585`. This crate cannot install it.
    pub async fn newer_firmware(&self) -> Result<Option<String>> {
        let (account, serial, firmware) = self
            .command(async |session, _| {
                Ok((
                    session.account.clone(),
                    session.recorder.serial.clone(),
                    session.firmware,
                ))
            })
            .await?;
        self.0
            .unless_cancelled(account.newer_firmware(&serial, firmware))
            .await
    }
}

/// Whether a reply is about `setting`. A short one matches, and fails to parse.
fn is_about(frame: &[u8], setting: u16) -> bool {
    frame.len() < 5 || wire::u16_at(frame, 3) == setting
}

impl PlaudSession {
    async fn setting(&mut self, operation: &Operation, setting: u16) -> Result<Option<u32>> {
        let payload = wire::read_setting(setting);
        let reply = self
            .optional(operation, &wire::SETTING, &payload, |frame| {
                is_about(frame, setting)
            })
            .await?;
        Ok(reply
            .map(|(_, value)| value)
            .filter(|&value| value != u32::MAX))
    }

    async fn change(&mut self, operation: &Operation, setting: u16, value: u32) -> Result<()> {
        let payload = wire::write_setting(setting, value);
        let limit = crate::session::REPLY_LIMIT;
        let (_, stored) = self
            .ask_within(operation, limit, &wire::SETTING, &payload, |frame| {
                is_about(frame, setting)
            })
            .await?;
        match stored {
            _ if stored == value => Ok(()),
            u32::MAX => Err(RecorderError::Unsupported {
                reason: "the firmware does not have this setting".into(),
            }),
            _ => Err(refused("the recorder kept its setting")),
        }
    }
}
