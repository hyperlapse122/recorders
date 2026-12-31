use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use recorders_core::{
    Load, MaintenanceCapabilities, MaintenanceSupport, Operation, Phase, Recorder, RecorderError,
    Result,
};

use crate::{
    live::{GensparkAudio, Live},
    session::{GensparkSession, refused},
    storage::format_answer,
};

/// The recorder's quality setting. What it changes in the sound is not known:
/// with each of them, the stored packets had the same size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum GensparkQuality {
    /// The value 0.
    Zero,
    /// The value 1, which `Recorder::start` uses.
    #[default]
    One,
    /// The value 2.
    Two,
}

/// Reaches the features that only this recorder has. Fails with `Unsupported`
/// for a recorder of another driver.
// Not a constructor: UniFFI 0.33 does not rename the error type of one.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn genspark_recorder(recorder: Arc<Recorder>) -> Result<Arc<GensparkRecorder>> {
    if recorder.is::<GensparkSession>() {
        Ok(Arc::new(GensparkRecorder {
            recorder,
            live: OnceLock::new(),
        }))
    } else {
        Err(RecorderError::Unsupported {
            reason: "this is not a SecondBrain Note".into(),
        })
    }
}

/// The features that only the SecondBrain Note has.
///
/// The three destructive methods send their command once. When its effect is
/// not confirmed, they fail with `UnknownOutcome`. Look at the recorder before
/// you try again.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct GensparkRecorder {
    recorder: Arc<Recorder>,
    live: OnceLock<Arc<Live>>,
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl GensparkRecorder {
    /// Reports the maintenance operations supported by the connected recorder.
    /// Unbinding and factory reset are available on SKU 602 with protocol 24.
    pub async fn maintenance_capabilities(&self) -> Result<MaintenanceCapabilities> {
        use MaintenanceSupport::{RequiresIdle, RequiresRegisteredIdleAndEmpty, Unsupported};

        self.command(async |session, _| {
            let reset = if session.recorder.can_be_reset() {
                RequiresRegisteredIdleAndEmpty
            } else {
                Unsupported
            };
            Ok(MaintenanceCapabilities {
                unbind_ownership: reset,
                format_storage: RequiresIdle,
                factory_reset: reset,
                reset_find_my: Unsupported,
                grant_access: Unsupported,
                revoke_access: Unsupported,
            })
        })
        .await
    }

    /// The owner id from the driver's credentials.
    ///
    /// The recorder does not know its owner's name, and shows its recordings to
    /// everyone who has the keys. Keep the downloads of different owners in
    /// different directories.
    pub async fn owner_id(&self) -> Result<String> {
        self.command(async |session, _| Ok(session.keys.owner_id.clone()))
            .await
    }

    /// Starts a recording with another quality than `Recorder::start`.
    pub async fn start_with_quality(&self, quality: GensparkQuality) -> Result<Phase> {
        self.command(async move |session, operation| {
            session.start_with(operation, quality as u8).await
        })
        .await
    }

    /// Waits for the next live audio.
    ///
    /// The connection keeps about the last minute from its start on, also while
    /// nobody calls this. The radio can lose audio without a sign, so use it to
    /// follow a recording and download the complete one afterwards. Each piece
    /// goes to one caller. Fails with `Disconnected` after the last one.
    pub async fn next_audio(&self) -> Result<GensparkAudio> {
        let live = match self.live.get() {
            Some(live) => live.clone(),
            None => {
                let live = self
                    .command(async |session, _| Ok(session.live.reader()))
                    .await?;
                self.live.get_or_init(|| live).clone()
            }
        };
        self.recorder.unless_cancelled(live.next()).await
    }

    /// Formats the storage. **This deletes every recording on the recorder**,
    /// also those that were never downloaded.
    pub async fn format_storage_and_delete_all_recordings(&self) -> Result<()> {
        self.command(async |session, operation| {
            session.require_idle(operation).await?;
            session.entries.clear();
            session
                .destroy(
                    operation,
                    "*APP#format#",
                    Duration::from_secs(30),
                    format_answer,
                )
                .await
        })
        .await
    }

    /// Removes the owner, so that anyone can register the recorder. Ends the
    /// connection.
    ///
    /// Needs a registered recorder without recordings, SKU 602 with protocol 24.
    pub async fn unbind_from_its_owner(&self) -> Result<()> {
        self.reset("*APP#unbound#1#", b"*DEV#unbound#0#0#").await
    }

    /// Resets the recorder to its factory state. Ends the connection.
    ///
    /// Has the same requirements as
    /// [`unbind_from_its_owner`](Self::unbind_from_its_owner).
    pub async fn erase_everything_and_factory_reset(&self) -> Result<()> {
        self.reset("*APP#default#", b"*DEV#default#0#").await
    }
}

impl GensparkRecorder {
    async fn command<T: Send + 'static>(
        &self,
        call: impl AsyncFnOnce(&mut GensparkSession, &Operation) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.recorder.run(Load::Command, call).await
    }

    async fn reset(&self, command: &'static str, done: &'static [u8]) -> Result<()> {
        self.command(async move |session, operation| {
            if !session.recorder.can_be_reset() {
                return Err(RecorderError::Unsupported {
                    reason: "only SKU 602 with protocol 24 was tested for this".into(),
                });
            }
            if !session.recorder.registered {
                return Err(RecorderError::NotRegistered);
            }
            session.require_idle(operation).await?;
            session.list(operation).await?;
            if !session.entries.is_empty() {
                return Err(refused("it still has recordings"));
            }
            session
                .destroy(operation, command, Duration::from_secs(8), |answer| {
                    (answer == done).then_some(true)
                })
                .await?;
            // What it was asked before is not valid anymore. The next call and
            // `listen` find the link closed.
            session.close().await;
            Ok(())
        })
        .await
    }
}
