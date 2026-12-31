use std::{
    future::Future,
    sync::{Arc, Mutex},
};

use event_listener::Event;
use futures_lite::future::or;

use crate::{CancelToken, Load, RecorderError, Result, lock};

/// Why an operation has to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    /// The caller cancelled this operation.
    Cancelled,
    /// The whole connection is closing.
    Closing,
}

impl Stop {
    pub(crate) fn error(self) -> RecorderError {
        match self {
            Self::Cancelled => RecorderError::Cancelled,
            Self::Closing => RecorderError::Disconnected {
                reason: "the application disconnected".into(),
            },
        }
    }
}

#[derive(Debug, Default)]
struct State {
    stop: Option<Stop>,
    /// Ignores a cancellation until `commit`, but not the end of the connection.
    shielded: bool,
    /// The caller cancelled while `shielded`.
    withdrawn: bool,
    /// Ignores both.
    committed: bool,
}

/// One running call, as its driver sees it.
///
/// The core never drops a driver's future to cancel it. It raises a flag here,
/// and the driver returns at a point where the recorder accepts the next
/// command. [`Link::receive`](crate::Link::receive) and
/// [`Context::limited`](crate::Context::limited) return early on that flag.
#[derive(Debug, Default)]
pub struct Operation {
    /// Read directly, because the caller may be too busy to pass a cancellation on.
    token: Option<Arc<CancelToken>>,
    state: Mutex<State>,
    changed: Event,
}

impl Operation {
    pub(crate) fn new(token: Option<Arc<CancelToken>>) -> Self {
        Self {
            token,
            ..Self::default()
        }
    }

    fn is_token_cancelled(&self) -> bool {
        self.token
            .as_ref()
            .is_some_and(|token| token.is_cancelled())
    }

    /// Fails when the operation has to stop.
    pub fn check(&self) -> Result<()> {
        let state = lock(&self.state);
        match state.stop {
            Some(stop) => Err(stop.error()),
            None if !state.shielded && !state.committed && self.is_token_cancelled() => {
                Err(Stop::Cancelled.error())
            }
            None => Ok(()),
        }
    }

    /// Completes with the reason when the operation has to stop.
    pub async fn stopped(&self) -> RecorderError {
        loop {
            let changed = self.changed.listen();
            if let Err(error) = self.check() {
                return error;
            }
            changed.await;
        }
    }

    /// Awaits `future`, or drops it when the operation has to stop.
    ///
    /// Use it only for a future that is safe to drop, such as a socket read.
    pub async fn race<T>(&self, future: impl Future<Output = Result<T>>) -> Result<T> {
        // Without this, a future that is always ready would hide the stop.
        self.check()?;
        or(future, async { Err(self.stopped().await) }).await
    }

    /// Call this directly before sending an irreversible command.
    ///
    /// It fails when the operation has to stop or its caller cancelled it, and
    /// then nothing may be sent. After it succeeds, nothing stops the
    /// operation, and every failure except a refusal means
    /// [`RecorderError::UnknownOutcome`]. The core does this for
    /// [`Session::delete`](crate::Session::delete).
    pub fn commit(&self) -> Result<()> {
        let mut state = lock(&self.state);
        match state.stop {
            Some(stop) => Err(stop.error()),
            None if state.withdrawn || self.is_token_cancelled() => Err(Stop::Cancelled.error()),
            None => {
                state.committed = true;
                Ok(())
            }
        }
    }

    /// Returns a fresh operation for the messages that end a stopped one.
    ///
    /// Give each of its waits a short deadline.
    pub fn wind_down(&self) -> Self {
        let operation = Self::default();
        operation.begin(Load::Command);
        operation
    }

    /// Marks the start of the work. Returns false when it must not start.
    ///
    /// From here on, a command ignores cancellation, because its driver could
    /// not tell a late reply from the reply to the next command.
    pub(crate) fn begin(&self, load: Load) -> bool {
        let mut state = lock(&self.state);
        state.shielded = load == Load::Command;
        if state.stop.is_none() && self.is_token_cancelled() {
            state.stop = Some(Stop::Cancelled);
        }
        state.stop.is_none()
    }

    pub(crate) fn is_stopped(&self) -> bool {
        lock(&self.state).stop.is_some()
    }

    pub(crate) fn stop(&self, stop: Stop) {
        {
            let mut state = lock(&self.state);
            if state.committed || state.stop.is_some() {
                return;
            }
            if state.shielded && stop == Stop::Cancelled {
                state.withdrawn = true;
                return;
            }
            state.stop = Some(stop);
        }
        self.changed.notify(usize::MAX);
    }

    pub(crate) fn is_committed(&self) -> bool {
        lock(&self.state).committed
    }
}
