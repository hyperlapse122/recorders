use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::Duration,
};

use event_listener::Event;
use recorders_core::{CancelToken, Context, Load, Operation, Recorder, RecorderError, Result};

use crate::{
    audio::LiveDecoder,
    session::{PlaudSession, refused},
    transfer::DATA_LIMIT,
    wire::FilePacket,
};

/// About ten minutes of audio, in pieces of 0.36 seconds.
const MAX_WAITING: usize = 1_700;

#[derive(Default)]
struct Queue {
    batches: VecDeque<Vec<u8>>,
    /// Set when no more batches follow, with the error that ended them.
    ended: Option<Option<RecorderError>>,
}

/// What the connection and the application share.
#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    changed: Event,
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn end(&self, error: Option<RecorderError>) {
        self.queue().ended.get_or_insert(error);
        self.changed.notify(usize::MAX);
    }
}

/// The connection's side of live audio.
pub(crate) struct Live {
    context: Context,
    id: u32,
    decoder: LiveDecoder,
    /// Gone when the application lost interest.
    shared: Weak<Shared>,
    heard: Duration,
}

impl Drop for Live {
    fn drop(&mut self) {
        // Without an earlier reason, the connection is over.
        self.end(Some(RecorderError::Disconnected {
            reason: "the connection of the live audio ended".into(),
        }));
    }
}

impl Live {
    pub(crate) fn deadline(&self) -> Duration {
        self.heard + DATA_LIMIT
    }

    fn end(&self, error: Option<RecorderError>) {
        if let Some(shared) = self.shared.upgrade() {
            shared.end(error);
        }
    }

    /// Passes on what a packet completes. Returns whether more may follow.
    pub(crate) fn take(&mut self, packet: FilePacket) -> bool {
        let Some(shared) = self.shared.upgrade() else {
            return false;
        };
        let (offset, data) = match packet {
            FilePacket::Data { id, offset, data } if id == self.id => (offset, data),
            FilePacket::Data { .. } => return true,
            FilePacket::Done { id } if id != self.id => return true,
            // It paused, stopped, or was the last part of a finished recording.
            FilePacket::Done { .. } | FilePacket::End { .. } => {
                shared.end(None);
                return false;
            }
        };
        self.heard = self.context.now();
        let batches = match self.decoder.push(offset, &data) {
            Ok(batches) => batches,
            Err(error) => {
                shared.end(Some(error));
                return false;
            }
        };
        if batches.is_empty() {
            return true;
        }
        let mut queue = shared.queue();
        queue.batches.extend(batches);
        let overflow = queue.batches.len() > MAX_WAITING;
        drop(queue);
        shared.changed.notify(usize::MAX);
        if overflow {
            shared.end(Some(refused("the application left the live audio unread")));
        }
        !overflow
    }
}

impl PlaudSession {
    /// Ends live audio. The recorder hears about it from [`finish_live`](Self::finish_live).
    pub(crate) fn end_live(&mut self, error: Option<RecorderError>) {
        if let Some(live) = self.live.take() {
            live.end(error);
            self.live_ended = true;
        }
    }

    /// Tells the recorder that live audio ended, when it did.
    pub(crate) async fn finish_live(&mut self, operation: &Operation) -> Result<()> {
        if std::mem::take(&mut self.live_ended) {
            self.stop_transfer(operation).await?;
        }
        Ok(())
    }

    async fn start_live(&mut self, operation: &Operation) -> Result<Arc<Shared>> {
        self.finish_live(operation).await?;
        let is_wanted = |live: &Live| live.shared.strong_count() > 0;
        if self.live.as_ref().is_some_and(is_wanted) {
            return Err(RecorderError::Busy);
        }
        self.end_live(None);
        self.finish_live(operation).await?;
        let id = self.require_active(operation).await?;
        self.start_transfer(operation, id, 0, 0).await?;
        let shared = Arc::<Shared>::default();
        self.live = Some(Live {
            context: self.context.clone(),
            id,
            decoder: LiveDecoder::new(self.account.key().clone()),
            shared: Arc::downgrade(&shared),
            heard: self.context.now(),
        });
        Ok(shared)
    }
}

/// The audio of a recording while it runs.
///
/// It starts with the beginning of the recording, and ends when the recording
/// pauses or stops. Other calls work in the meantime. Dropping it stops the
/// audio, not the recording.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct PlaudLiveAudio {
    recorder: Arc<Recorder>,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for PlaudLiveAudio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaudLiveAudio").finish_non_exhaustive()
    }
}

impl PlaudLiveAudio {
    pub(crate) async fn start(recorder: Arc<Recorder>) -> Result<Self> {
        let shared = recorder
            .run(
                Load::Command,
                async |session: &mut PlaudSession, operation: &Operation| {
                    session.start_live(operation).await
                },
            )
            .await?;
        // A cancelled start can still succeed, and `stop` has to work then.
        let recorder = recorder.with_cancel(CancelToken::new());
        Ok(Self { recorder, shared })
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl PlaudLiveAudio {
    /// Waits for the next piece, 0.36 seconds of audio as a complete Ogg
    /// Opus file. Returns `None` when the audio ended.
    ///
    /// The driver keeps about ten minutes that nobody read, and then ends the
    /// live audio with an error.
    ///
    /// Cancelling a Swift `Task` does not end the wait. Call [`stop`](Self::stop).
    pub async fn next(&self) -> Result<Option<Vec<u8>>> {
        loop {
            let changed = self.shared.changed.listen();
            {
                let mut queue = self.shared.queue();
                if let Some(batch) = queue.batches.pop_front() {
                    return Ok(Some(batch));
                }
                if let Some(error) = &queue.ended {
                    return error.clone().map_or(Ok(None), Err);
                }
            }
            changed.await;
        }
    }

    /// Stops the audio. The recording goes on. Pieces that wait can still be read.
    pub async fn stop(&self) -> Result<()> {
        let shared = Arc::downgrade(&self.shared);
        self.recorder
            .run(
                Load::Command,
                async move |session: &mut PlaudSession, operation: &Operation| {
                    if session
                        .live
                        .as_ref()
                        .is_some_and(|live| live.shared.ptr_eq(&shared))
                    {
                        session.end_live(None);
                    }
                    session.finish_live(operation).await
                },
            )
            .await
    }
}
